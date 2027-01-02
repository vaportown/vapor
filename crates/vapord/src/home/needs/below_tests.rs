// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::super::tests::{
    CHOICE, INSTANCE, OUTSIDE, TEXT, ask, client_prompt, content, open as record, post, state,
    until, wrapper,
};
use super::super::{idle_source, read as queue};
use super::*;
use crate::session_approval::test_prompt_request;
use axum::body::{Body, to_bytes};
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::Cell;
use tokio::sync::watch;
use tokio::time::{advance, timeout};
use tower::ServiceExt;
use vapor_events::Timestamp;
use vapor_proto::below::{ACT, DETAILS, Pane, READ};
use vapor_proto::home::{Given, Refusal};
use vapor_proto::{
    AccountId, AdoptSessionRequest, AttentionKind, ProviderKind, SessionId, TaskState,
};

/// A session that this process runs.
struct Session {
    state: DaemonState,
    name: &'static str,
    /// Of its record.
    id: String,
    /// Its wrapper's token.
    token: String,
    /// The token that its agent has.
    agent: String,
    /// Numbers the wrapper's polls.
    polls: Cell<u64>,
}

impl Session {
    async fn new(state: &DaemonState, name: &'static str) -> Self {
        Self::on(state, name, "codex:work", None).await
    }

    async fn on(state: &DaemonState, name: &'static str, login: &str, block: Option<&str>) -> Self {
        let adopt = AdoptSessionRequest {
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId(name.into()),
            account_id: AccountId(login.into()),
            provider: ProviderKind::Codex,
            cwd: "/w".into(),
            rex_session: None,
            rex_block: block.map(str::to_owned),
            native_session_id: None,
        };
        let task = state.adopt_session(adopt).await.unwrap();
        let (token, agent) = state.tokens().issue(name, "report").unwrap().unwrap();
        Self {
            state: state.clone(),
            name,
            id: task.id,
            token,
            agent,
            polls: Cell::new(0),
        }
    }

    fn says(&self, have: Option<u64>, shows: Option<&str>) -> Read {
        Read {
            format: wire::FORMAT,
            session_id: self.name.into(),
            instance: INSTANCE.into(),
            have,
            shows: shows.into_iter().map(str::to_owned).collect(),
            writing: Vec::new(),
            draft: None,
        }
    }

    fn asks_for(&self, request: HomeRequest) -> Act {
        Act {
            format: wire::FORMAT,
            session_id: self.name.into(),
            instance: INSTANCE.into(),
            request,
        }
    }

    /// Sends this as its wrapper.
    async fn send(&self, path: &str, body: &impl Serialize) -> Result<Vec<u8>, StatusCode> {
        let (status, reply) = post(&self.state, wrapper(), &self.token, path, body).await;
        if status == StatusCode::OK {
            Ok(reply)
        } else {
            Err(status)
        }
    }

    async fn try_read(&self, have: Option<u64>, shows: Option<&str>) -> Result<Asks, StatusCode> {
        let reply = self.send(READ, &self.says(have, shows)).await?;
        Ok(serde_json::from_slice(&reply).unwrap())
    }

    async fn read(&self, have: Option<u64>, shows: Option<&str>) -> Asks {
        self.try_read(have, shows).await.unwrap()
    }

    async fn act(&self, request: HomeRequest) -> Result<HomeReply, StatusCode> {
        let reply = self.send(ACT, &self.asks_for(request)).await?;
        Ok(serde_json::from_slice(&reply).unwrap())
    }

    /// The poll that a wrapper always has open. Returns the revision, and how long it took.
    async fn poll(&self, applied: Option<u64>) -> (Option<u64>, Duration) {
        self.polls.update(|polls| polls + 1);
        let body = json!({
            "sequence": self.polls.get(), "session_id": self.name, "instance": INSTANCE,
            "limits": {
                "permissions": "review", "launch_questions": false, "transient_retries": true,
            },
            "applied_revision": applied,
        });
        let at = Instant::now();
        let reply = self.send("/v2/session-approval/sync", &body).await.unwrap();
        let status: Value = serde_json::from_slice(&reply).unwrap();
        (status["revision"].as_u64(), at.elapsed())
    }

    /// Starts to poll. The receiver changes when something ends a poll early.
    async fn hint(&self) -> watch::Receiver<()> {
        self.poll(None).await;
        test_prompt_request(&self.state, &SessionId(self.name.into()))
    }

    /// `vapor ask` in this session. Returns the ID of the question.
    async fn vapor_ask(&self, title: &str) -> String {
        let id = title.replace([' ', '?'], "-");
        let body = json!({"request_id": id, "title": title, "session": self.name});
        let path = "/v2/notifications";
        let (status, reply) = post(&self.state, wrapper(), &self.agent, path, &body).await;
        assert_eq!(status, StatusCode::OK);
        let opened: Value = serde_json::from_slice(&reply).unwrap();
        opened["notification"]["id"].as_str().unwrap().to_owned()
    }

    /// The person can answer these only somewhere else.
    async fn takes_no_answer_to(&self, needs: &[Need]) {
        let before = queue(&self.state);
        for need in needs {
            let later = HomeRequest::Later {
                need: need.id.clone(),
            };
            for request in [answers(need, text("Yes")), later] {
                let sent = self.act(request).await;
                assert_eq!(sent, Err(StatusCode::FORBIDDEN), "{}", need.text);
            }
        }
        assert_eq!(queue(&self.state), before);
    }

    /// What `vapor ask` hears when it waits for the answer.
    async fn hears(&self, need: &str) -> Value {
        let path = format!("/v2/notifications/{need}/answer?wait=30");
        let mut request = axum::http::Request::get(path)
            .header("authorization", format!("Bearer {}", self.agent))
            .body(Body::empty())
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(wrapper()));
        let app = crate::http::router(self.state.clone());
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    /// The client's own question tool, which its hook holds until the person answers.
    async fn client_asks(&self, prompt: &str) -> (StatusCode, Vec<u8>) {
        let field = json!({"prompt": prompt, "labels": ["Test", "Build"], "many": false});
        let path = vapor_notify::question::ASK;
        post(&self.state, wrapper(), &self.agent, path, &field).await
    }
}

fn answers(need: &Need, given: Given) -> HomeRequest {
    HomeRequest::Answer {
        need: need.id.clone(),
        seen: need.seen.clone(),
        given,
    }
}

fn text(words: &str) -> Given {
    Given::Text(words.into())
}

fn row(state: &DaemonState, id: &str) -> NotificationRow {
    let db = state.vapor_store().unwrap();
    db.notification(id).unwrap().unwrap()
}

/// Whether this is still open after five seconds.
async fn waits(request: impl Future) -> bool {
    timeout(Duration::from_secs(5), request).await.is_err()
}

// [sessions.live] The pane is the wrapper's own. It can neither
// inspect another session nor mark a question as visible just by reading.
#[tokio::test(start_paused = true)]
async fn the_reader_follows_its_rex_pane_and_setting_without_touching_questions() {
    let dir = crate::TempDir::new("session-details");
    let state = state().with_home_dir(dir.to_path_buf());
    let one = Session::on(&state, "s1", "codex:work", Some("pane")).await;
    let other = Session::new(&state, "s2").await;
    let id = ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let read = async |s: &Session, have| {
        let body = s.send(DETAILS, &s.says(have, Some(&id))).await.unwrap();
        serde_json::from_slice::<Pane>(&body).unwrap()
    };
    let pane = read(&one, None).await;
    let data = pane.details.unwrap();
    assert_eq!(data.session.id, one.id);
    assert!(data.session.login.is_none());
    assert!(data.session.archive_revision.is_none());
    assert!(data.mission.is_none());
    assert!(read(&other, None).await.details.is_none());
    assert_eq!(
        other.send(DETAILS, &one.says(None, None)).await,
        Err(StatusCode::FORBIDDEN)
    );
    assert_eq!(
        one.send(DETAILS, &other.says(None, None)).await,
        Err(StatusCode::FORBIDDEN)
    );
    let set = async |key, on| {
        let set = HomeRequest::Set {
            to: [(key, on)].into(),
            quality: None,
            local_model: None,
            confirm: false,
        };
        assert_eq!(carry_out(&state, set).await, HomeReply::Done);
    };
    let mut held = Box::pin(read(&one, Some(pane.version)));
    assert!(waits(&mut held).await);
    set(Setting::SessionDetails, false).await;
    let off = timeout(Duration::from_secs(4), held).await.unwrap();
    assert!(off.details.is_none());
    assert_eq!(one.read(None, None).await.needs[0].id, id);
    set(Setting::SessionQuestions, false).await;
    set(Setting::SessionDetails, true).await;
    let back = read(&one, Some(off.version)).await;
    assert_eq!(back.details.unwrap().session.id, one.id);
    assert!(one.read(None, None).await.needs.is_empty());
}

// [sessions.live] A chart follows the open reader without creating a
// Home screen, holding the editor or keeping a cursor after cancellation.
#[tokio::test(start_paused = true)]
async fn a_pane_only_requests_a_chart_while_reading_its_details() {
    let dir = crate::TempDir::new("pane-fuel");
    let state = state().with_home_dir(dir.to_path_buf());
    let one = Session::on(&state, "s1", "codex:work", Some("pane")).await;
    let read = async |expanded, have| {
        let request = vapor_proto::below::PaneRead {
            format: wire::FORMAT,
            session_id: one.name.into(),
            instance: INSTANCE.into(),
            expanded,
            have,
            log_through: None,
        };
        let body = one.send(DETAILS, &request).await.unwrap();
        serde_json::from_slice::<Pane>(&body).unwrap()
    };
    let charts = || {
        let mut ids = Vec::new();
        state.used().add_panes(&mut ids);
        ids
    };
    for expanded in [false, true, false] {
        let pane = read(expanded, None).await;
        assert!(pane.details.is_some());
        let mut held = Box::pin(read(expanded, Some(pane.version)));
        assert!(waits(&mut held).await);
        assert_eq!(
            charts(),
            if expanded {
                vec![one.id.clone()]
            } else {
                vec![]
            }
        );
        assert!(!state.home_signal().looks.working_in(&one.id));
        drop(held);
        assert!(charts().is_empty());
    }
}

// [queue.person-answers] An agent could answer itself.
#[cfg(unix)]
#[tokio::test]
async fn only_the_process_that_runs_a_session_gets_its_questions() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let other = Session::new(&state, "s2").await;
    ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let asked = queue(&state);
    let read = json!(one.says(None, None));
    let answer = json!(one.asks_for(answers(&asked[0], Given::One("0".into()))));
    let mut unmarked = [read.clone(), answer.clone()];
    let mut cat = std::process::Command::new("cat");
    let mut child = cat.stdin(std::process::Stdio::piped()).spawn().unwrap();
    for (path, body) in [(READ, &read), (ACT, &answer), (DETAILS, &read)] {
        for (who, peer, token) in [
            ("the person", OUTSIDE, "person"),
            ("the person in the session", wrapper(), "person"),
            ("the agent", wrapper(), &one.agent),
            ("another wrapper", wrapper(), &other.token),
            ("a child", Peer::Process(child.id()), &one.token),
            ("another process", OUTSIDE, &one.token),
            ("nobody", Peer::Unknown, &one.token),
        ] {
            let (status, _) = post(&state, peer, token, path, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{who} {path}");
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    // The same wrapper, through a listener on another interface.
    let app = crate::events_v2::routes(state.clone(), HostRule::Remote, Some("remote".into()));
    let app = app.with_state(state.clone());
    for (path, body) in [(READ, &read), (ACT, &answer), (DETAILS, &read)] {
        let mut request = axum::http::Request::post(path.trim_start_matches("/v2"))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", one.token))
            .body(Body::from(body.to_string()))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(wrapper()));
        let status = app.clone().oneshot(request).await.unwrap().status();
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    for (path, body) in [READ, ACT].into_iter().zip(&mut unmarked) {
        body["instance"] = json!("");
        assert_eq!(one.send(path, body).await, Err(StatusCode::FORBIDDEN));
    }
    assert_eq!(queue(&state), asked);
    assert_eq!(one.read(None, None).await.needs, asked);
    let sent = one.act(answers(&asked[0], Given::One("0".into()))).await;
    assert_eq!(sent, Ok(HomeReply::Done));
}

// A wrapper goes on with its own release when the daemon is replaced.
#[tokio::test]
async fn a_wrapper_with_another_format_hears_that_and_nothing_else() {
    let one = Session::new(&state(), "s1").await;
    for format in [wire::FORMAT - 1, wire::FORMAT + 1] {
        for path in [READ, ACT, DETAILS] {
            let mut body = json!({
                "format": format, "session_id": "s1", "instance": INSTANCE, "request": "all",
            });
            assert_eq!(
                one.send(path, &body).await,
                Err(StatusCode::UPGRADE_REQUIRED)
            );
            body["session_id"] = json!("s2");
            assert_eq!(one.send(path, &body).await, Err(StatusCode::FORBIDDEN));
        }
    }
    let body = json!({"format": wire::FORMAT, "session_id": "s1", "instance": INSTANCE});
    assert_eq!(one.send(ACT, &body).await, Err(StatusCode::BAD_REQUEST));
}

// [queue.first]
#[tokio::test]
async fn a_session_has_its_own_questions_in_the_order_of_the_queue() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let two = Session::new(&state, "s2").await;
    ask(&state, "Which branch?", Some(&one.id), 20, TEXT);
    ask(&state, "Which store?", Some(&one.id), 10, CHOICE);
    ask(&state, "Which of the two?", Some(&two.id), 5, TEXT);
    ask(&state, "Which machine?", None, 4, TEXT);
    // The session has work to look at, which is no question.
    let mut work = content("Look at the draft", Some(&one.id), TEXT);
    work.need = super::super::Asks::Review;
    record(&state, work, 3);
    client_prompt(&state, "s1", AttentionKind::Permission, "Run ls?", 1);

    let mut call = Box::pin(one.client_asks("Which job?"));
    let all = tokio::select! {
        _ = &mut call => panic!("the hook returned without an answer"),
        needs = until(&state, |ns| ns.len() == 7) => needs,
    };
    let asks = one.read(None, None).await;
    let titles: Vec<_> = asks.needs.iter().map(|need| &*need.text).collect();
    assert_eq!(titles, ["Which job?", "Which store?", "Which branch?"]);
    let same: Vec<_> = all
        .into_iter()
        .filter(|need| titles.contains(&&*need.text))
        .collect();
    assert_eq!(asks.needs, same);
    assert_eq!(two.read(None, None).await.needs.len(), 1);
}

// [queue.answer-once] The client shows these in the same terminal, and takes the key itself.
#[tokio::test]
async fn a_prompt_that_the_client_shows_is_not_shown_twice() {
    let menu = json!({"session_id": "s1", "instance": INSTANCE, "menu": {"id": 1, "text": "ls"}});
    let form = json!({"session_id": "s1", "instance": INSTANCE, "form": {
        "id": 1, "original": "Which target?", "input": {"choices": ["Desktop", "Phone"]},
    }});
    for (kind, path, report) in [
        (AttentionKind::Permission, vapor_notify::menu::PATH, menu),
        (AttentionKind::Question, "/v2/question/timed", form),
    ] {
        let state = state();
        let one = Session::new(&state, "s1").await;
        client_prompt(&state, "s1", kind, "Waiting for your answer", 1);
        let mut shown = Box::pin(one.send(path, &report));
        let all = tokio::select! {
            _ = &mut shown => panic!("the client's prompt ended"),
            needs = until(&state, |ns| ns[0].reply != wire::Reply::Pane) => needs,
        };
        assert_eq!(one.read(None, None).await.needs, []);
        one.takes_no_answer_to(&all).await;
    }
}

#[tokio::test]
async fn the_same_questions_have_the_same_version_in_the_next_daemon() {
    let dir = crate::TempDir::new("below-version");
    let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None)
        .with_home_dir(dir.to_path_buf());
    let one = Session::new(&state, "s1").await;
    // The start of the SHA-256 hash of `[]`.
    assert_eq!(one.read(None, None).await.version, 0x4f53_cda1_8c2b_aa0c);
    ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let before = one.read(None, None).await;

    let next = state.restarted().with_home_dir(dir.to_path_buf());
    next.reload_tasks();
    let (needs, editor) = list(&next, &one.id).unwrap();
    assert!(editor.is_none());
    assert_eq!(version(&needs), before.version);
    assert_eq!(needs, before.needs);

    ask(&state, "Which branch?", Some(&one.id), 2, TEXT);
    assert_ne!(one.read(None, None).await.version, before.version);
}

// [queue.changed]
#[tokio::test(start_paused = true)]
async fn a_held_request_ends_when_the_session_asks_and_when_home_answers() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let two = Session::new(&state, "s2").await;
    let none = one.read(None, None).await;
    assert_eq!(none, one.read(Some(1), None).await);

    let mut held = Box::pin(one.read(Some(none.version), None));
    assert!(waits(&mut held).await);
    two.vapor_ask("Which branch?").await;
    assert!(waits(&mut held).await);
    let at = Instant::now();
    let need = one.vapor_ask("Which store?").await;
    let asks = held.await;
    assert_eq!(asks.needs.len(), 1);
    assert_eq!(asks.needs[0].id, need);

    let mut held = Box::pin(one.read(Some(asks.version), Some(&need)));
    assert!(waits(&mut held).await);
    let done = carry_out(&state, answers(&asks.needs[0], text("Postgres"))).await;
    assert_eq!(done, HomeReply::Done);
    assert_eq!(held.await, none);

    // The hook of the client holds this one, and it goes with the hook.
    let mut held = Box::pin(one.read(Some(none.version), None));
    assert!(waits(&mut held).await);
    let mut call = Box::pin(one.client_asks("Which job?"));
    let asks = tokio::select! {
        _ = &mut call => panic!("the hook returned without an answer"),
        asks = held => asks,
    };
    assert_eq!(asks.needs[0].text, "Which job?");
    let mut held = Box::pin(one.read(Some(asks.version), None));
    assert!(waits(&mut held).await);
    drop(call);
    assert_eq!(held.await, none);
    assert!(at.elapsed() < Duration::from_secs(16), "{:?}", at.elapsed());
}

#[tokio::test(start_paused = true)]
async fn a_held_request_ends_with_the_same_after_its_time_and_with_the_daemon() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let asks = one.read(None, None).await;
    let at = Instant::now();
    assert_eq!(one.read(Some(asks.version), None).await, asks);
    let held = at.elapsed().as_secs_f64();
    assert!((held - HOLD_SECS as f64).abs() < 0.1, "{held}");

    let mut held = Box::pin(one.try_read(Some(asks.version), None));
    assert!(waits(&mut held).await);
    state.event_log().close();
    assert_eq!(held.await, Err(StatusCode::SERVICE_UNAVAILABLE));
}

// [queue.changed] No question is gone because the store can't be read.
#[tokio::test(start_paused = true)]
async fn an_unreadable_store_ends_no_question_below_its_client() {
    let dir = crate::TempDir::new("below-store");
    let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None)
        .with_home_dir(dir.to_path_buf());
    let one = Session::new(&state, "s1").await;
    let clock = state.start_notifications();
    let need = ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let asks = one.read(None, None).await;
    let mut held = Box::pin(one.try_read(Some(asks.version), Some(&need)));
    assert!(waits(&mut held).await);
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute_batch("ALTER TABLE notifications RENAME TO unavailable")
        .unwrap();
    touch(&state);
    assert!(waits(&mut held).await);
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    assert_eq!(held.await, Err(unavailable));
    assert_eq!(one.try_read(None, None).await, Err(unavailable));
    let sent = one.act(answers(&asks.needs[0], Given::One("0".into())));
    assert_eq!(
        sent.await,
        Ok(HomeReply::Refused {
            why: Refusal::Failed,
            say: "Vapor couldn't save that. Try again.".into(),
        })
    );

    // A held request looks again, although nothing says that the store can be read.
    let mut held = Box::pin(one.read(Some(asks.version), None));
    assert!(waits(&mut held).await);
    raw.execute_batch("ALTER TABLE unavailable RENAME TO notifications")
        .unwrap();
    ask(&state, "Which branch?", Some(&one.id), 2, TEXT);
    let at = Instant::now();
    assert_eq!(held.await.needs.len(), 2);
    assert!(at.elapsed() < Duration::from_secs(2), "{:?}", at.elapsed());
    clock.abort();
}

// [queue.answer-once]
#[tokio::test]
async fn an_answer_below_the_client_is_the_one_that_home_gives() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let mut given = Vec::new();
    for (title, below) in [("Which store?", false), ("Which branch?", true)] {
        let id = one.vapor_ask(title).await;
        let need = one.read(None, None).await.needs.remove(0);
        assert_eq!(need.id, id);
        let request = answers(&need, text("The first."));
        let answer = async {
            if below {
                one.act(request).await.unwrap()
            } else {
                carry_out(&state, request).await
            }
        };
        let (heard, reply) = tokio::join!(one.hears(&id), answer);
        assert_eq!(reply, HomeReply::Done);
        assert_eq!(heard["resolution"]["text"], "The first.");
        let done = row(&state, &id).life.resolution.unwrap();
        given.push((done.reason, done.action, done.value, done.text));

        let gone = Ok(HomeReply::Refused {
            why: Refusal::Gone,
            say: "Already answered.".into(),
        });
        assert_eq!(one.act(answers(&need, text("The second."))).await, gone);
    }
    assert_eq!(given[0], given[1]);
    assert_eq!(queue(&state), []);
}

// [queue.answer-once]
#[tokio::test]
async fn an_answer_below_the_client_reaches_the_hook_that_holds_the_question() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let person = async {
        let needs = until(&state, |ns| !ns.is_empty()).await;
        assert_eq!(one.read(None, None).await.needs, needs);
        one.act(answers(&needs[0], Given::One("1".into()))).await
    };
    let ((status, heard), reply) = tokio::join!(one.client_asks("Which job?"), person);
    assert_eq!(reply, Ok(HomeReply::Done));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(heard, br#"["Build"]"#);
}

// [queue.person-answers]
#[tokio::test]
async fn a_wrapper_can_do_nothing_but_answer_the_questions_of_its_session() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let two = Session::new(&state, "s2").await;
    let own = ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    ask(&state, "Which branch?", Some(&two.id), 2, TEXT);
    ask(&state, "Which machine?", None, 3, TEXT);
    let mut work = content("Look at the draft", Some(&one.id), TEXT);
    work.need = super::super::Asks::Review;
    record(&state, work, 4);
    // The queue has no question that asks for no attention.
    let mut quiet = content("Which color?", Some(&one.id), TEXT);
    quiet.urgency = vapor_notify::Urgency::Passive;
    let quiet = record(&state, quiet, 5);
    let mut call = Box::pin(two.client_asks("Which job?"));
    let before = tokio::select! {
        _ = &mut call => panic!("the hook returned without an answer"),
        needs = until(&state, |ns| ns.len() == 5) => needs,
    };
    let (of_this, others): (Vec<_>, Vec<_>) = before.iter().cloned().partition(|n| n.id == own);
    assert_eq!((of_this.len(), others.len()), (1, 4));
    one.takes_no_answer_to(&others).await;
    for request in [
        HomeRequest::Later {
            need: quiet.clone(),
        },
        HomeRequest::Open {
            session: one.id.clone(),
            from: None,
            need: Some(own),
        },
        HomeRequest::Set {
            to: [(Setting::SessionQuestions, false)].into(),
            quality: None,
            local_model: None,
            confirm: false,
        },
    ] {
        assert_eq!(one.act(request).await, Err(StatusCode::FORBIDDEN));
    }
    assert_eq!(queue(&state), before);
    assert!(row(&state, &quiet).life.snoozed_until.is_none());
}

// [queue.changed]
#[tokio::test]
async fn an_answer_to_an_earlier_version_is_refused_in_words() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    ask(&state, "Which store?", Some(&one.id), 7, CHOICE);
    let mut need = one.read(None, None).await.needs.remove(0);
    need.seen = "6".into();
    let refused = one.act(answers(&need, Given::One("0".into()))).await;
    assert_eq!(
        refused,
        Ok(HomeReply::Refused {
            why: Refusal::Changed,
            say: "It changed. Read it again.".into(),
        })
    );
    assert!(row(&state, &need.id).life.resolution.is_none());
}

// [queue.changed]
#[tokio::test]
async fn an_answer_to_a_question_that_is_gone_hears_why() {
    let one = Session::new(&state(), "s1").await;
    for (need, why, say) in [
        ("missing", Refusal::Gone, "It was taken back."),
        (
            "native-missing",
            Refusal::Changed,
            "It changed. Read it again.",
        ),
    ] {
        let refused = HomeReply::Refused {
            why,
            say: say.into(),
        };
        let answer = HomeRequest::Answer {
            need: need.into(),
            seen: "1".into(),
            given: text("Yes"),
        };
        assert_eq!(one.act(answer).await, Ok(refused.clone()));
        let later = HomeRequest::Later { need: need.into() };
        assert_eq!(one.act(later).await, Ok(refused));
    }
}

// [queue.next]
#[tokio::test]
async fn later_puts_a_question_of_the_session_last_and_keeps_it() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let first = ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let put_off = || HomeRequest::Later {
        need: first.clone(),
    };
    let alone = one.read(None, None).await;
    assert_eq!(one.act(put_off()).await, Ok(HomeReply::Done));
    assert!(row(&state, &first).life.snoozed_until.is_some());
    // The queue has no word for it, so the wrapper has to remember what it put away.
    assert_eq!(one.read(None, None).await, alone);

    let second = ask(&state, "Which branch?", Some(&one.id), 2, TEXT);
    let needs = one.read(None, None).await.needs;
    assert_eq!([&needs[0].id, &needs[1].id], [&second, &first]);
    assert_eq!(needs, queue(&state));
}

// [queue.first]
#[tokio::test(start_paused = true)]
async fn the_question_that_the_person_came_from_is_named_once() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let need = ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let asks = one.read(None, None).await;
    assert_eq!(asks.opened, None);
    let comes = |need: &str| tell_wrapper(&state, &one.id, need.into());

    let mut held = Box::pin(one.read(Some(asks.version), Some(&need)));
    assert!(waits(&mut held).await);
    comes(&need);
    let told = held.await;
    assert_eq!(told.opened.as_deref(), Some(&*need));
    assert_eq!((told.version, &told.needs), (asks.version, &asks.needs));
    assert_eq!(one.read(None, None).await.opened, None);

    // Another request took the place of the first one.
    let mut old = Box::pin(one.read(Some(asks.version), None));
    assert!(waits(&mut old).await);
    let mut new = Box::pin(one.read(Some(asks.version), None));
    assert!(waits(&mut new).await);
    comes(&need);
    assert!(waits(&mut old).await);
    assert_eq!(new.await.opened.as_deref(), Some(&*need));
    drop(old);

    // It waits for a wrapper that is between two requests, and not for long.
    comes(&need);
    advance(FRESH - Duration::from_millis(1)).await;
    assert_eq!(one.read(None, None).await.opened.as_deref(), Some(&*need));
    comes(&need);
    advance(FRESH).await;
    assert_eq!(one.read(None, None).await.opened, None);

    comes("answered-meanwhile");
    assert_eq!(one.read(None, None).await.opened, None);
}

// [queue.first]
#[tokio::test(start_paused = true)]
async fn a_question_below_its_client_calls_nobody_to_home() {
    let state = state();
    let one = Session::on(&state, "s1", "codex:work", Some("block")).await;
    let need = ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let other = ask(&state, "Which branch?", Some(&one.id), 1, TEXT);
    let asks = one.read(None, None).await;
    let have = Some(asks.version);
    let calls = |id: &str| {
        let seen = &asks.needs.iter().find(|need| need.id == id).unwrap().seen;
        let at = Timestamp::from_millis(1 + wire::IDLE_MS);
        idle_source(&state, id, seen, at).is_some()
    };
    assert!(calls(&need) && calls(&other));

    let mut held = Box::pin(one.read(have, Some(&need)));
    assert!(waits(&mut held).await);
    assert!(!calls(&need) && calls(&other));
    // The wrapper asks again, and its earlier request ends after that.
    let mut next = Box::pin(one.read(have, Some(&need)));
    assert!(waits(&mut next).await);
    drop(held);
    advance(2 * GAP).await;
    assert!(!calls(&need));
    // Its rows still stand there until it has asked again.
    drop(next);
    advance(GAP - Duration::from_millis(1)).await;
    assert!(!calls(&need));
    advance(Duration::from_millis(1)).await;
    assert!(calls(&need));
    // A wrapper that shows something else says so.
    let mut held = Box::pin(one.read(have, Some(&other)));
    assert!(waits(&mut held).await);
    assert!(calls(&need) && !calls(&other));
}

// [queue.first] A wrapper whose session asks nothing has only this request open.
#[tokio::test(start_paused = true)]
async fn the_wrappers_other_poll_ends_when_its_session_asks() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let two = Session::new(&state, "s2").await;
    let revision = one.poll(None).await.0;
    let moment = Duration::from_millis(100);
    let quiet = Duration::from_secs(10);
    assert!(one.poll(revision).await.1 >= quiet);

    let mut held = Box::pin(one.poll(revision));
    assert!(waits(&mut held).await);
    two.vapor_ask("Which branch?").await;
    assert!(timeout(Duration::from_secs(1), &mut held).await.is_err());
    one.vapor_ask("Which store?").await;
    assert!(held.await.1 < Duration::from_secs(6) + moment);
    assert!(
        one.poll(revision).await.1 >= quiet,
        "it hears of each question once"
    );

    // This one comes between two polls.
    one.vapor_ask("Which machine?").await;
    assert!(one.poll(revision).await.1 < moment);
    assert!(one.poll(revision).await.1 >= quiet);

    let mut held = Box::pin(one.poll(revision));
    assert!(waits(&mut held).await);
    let mut call = Box::pin(one.client_asks("Which job?"));
    let took = tokio::select! {
        _ = &mut call => panic!("the hook returned without an answer"),
        (_, took) = held => took,
    };
    assert!(took < Duration::from_secs(5) + moment);
}

// [settings.now]
#[tokio::test(start_paused = true)]
async fn the_setting_empties_and_fills_the_rows_of_a_held_request() {
    let dir = crate::TempDir::new("below-setting");
    let state = state().with_home_dir(dir.to_path_buf());
    let one = Session::new(&state, "s1").await;
    let need = ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let asks = one.read(None, None).await;
    assert_eq!(asks.needs.len(), 1, "it is on without a file");
    let set = async |on| {
        let set = HomeRequest::Set {
            to: [(Setting::SessionQuestions, on)].into(),
            quality: None,
            local_model: None,
            confirm: false,
        };
        assert_eq!(carry_out(&state, set).await, HomeReply::Done);
    };

    let mut held = Box::pin(one.read(Some(asks.version), Some(&need)));
    assert!(waits(&mut held).await);
    set(false).await;
    let off = held.await;
    assert_eq!(off.needs, []);
    assert_eq!(queue(&state).len(), 1, "the question stays on Home");

    let mut held = Box::pin(one.read(Some(off.version), None));
    assert!(waits(&mut held).await);
    set(true).await;
    assert_eq!(held.await, asks);
}

// [queue.first]
#[tokio::test(start_paused = true)]
async fn only_a_session_that_comes_forward_hears_what_the_person_came_for() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    // A question with a deadline outlives its session.
    let mut timed = content("Deploy?", Some(&one.id), TEXT);
    timed.request.as_mut().unwrap().expires = Some(Timestamp::from_secs(4_102_444_800));
    let request = HomeRequest::Open {
        session: one.id.clone(),
        from: None,
        need: Some(record(&state, timed, 1)),
    };
    // No Rex answers in this test.
    let reply = carry_out(&state, request.clone()).await;
    let why = Refusal::Rex;
    let refused = matches!(&reply, HomeReply::Refused { why: is, .. } if *is == why);
    assert!(refused, "{reply:?}");
    // Without a conversation to go on with, Home gets the session's request back.
    let mut task = state.get_task(&one.id).unwrap();
    task.state = TaskState::Exited;
    task.prompt = "Build the store".into();
    state.hold_tasks().upsert(task);
    let reply = carry_out(&state, request).await;
    assert!(matches!(reply, HomeReply::Draft { .. }), "{reply:?}");
    assert!(state.notifications().menus.below.lock().opened.is_empty());
}

// [queue.first]
#[tokio::test]
async fn opening_a_question_brings_its_session_forward_and_names_the_question() {
    use crate::rex_link::tests::{FakeRex, groups, until as rex_is, willing};
    use vapor_proto::home::Rex;

    let fake = FakeRex::new();
    let state = fake.daemon();
    let _rex = fake.serve(groups(), willing);
    rex_is(&state, Rex::Connected).await;
    let one = Session::on(&state, "s1", "codex:work", Some("b-2")).await;
    ask(&state, "Which store?", Some(&one.id), 1, CHOICE);
    let mut call = Box::pin(one.client_asks("Which job?"));
    let needs = tokio::select! {
        _ = &mut call => panic!("the hook returned without an answer"),
        needs = until(&state, |ns| ns.len() == 2) => needs,
    };
    let mut hint = one.hint().await;
    let version = one.read(None, None).await.version;
    for need in needs {
        let request = HomeRequest::Open {
            session: one.id.clone(),
            from: Some("b-1".into()),
            need: Some(need.id.clone()),
        };
        let held = one.read(Some(version), Some(&need.id));
        let (told, reply) = tokio::join!(held, carry_out(&state, request));
        assert_eq!(reply, HomeReply::Done);
        assert_eq!(told.opened, Some(need.id));
        assert!(hint.has_changed().unwrap());
        hint.mark_unchanged();
    }
    // Somebody who opens the session for another reason types to the agent.
    let request = HomeRequest::Open {
        session: one.id.clone(),
        from: Some("b-1".into()),
        need: None,
    };
    assert_eq!(carry_out(&state, request).await, HomeReply::Done);
    assert!(!hint.has_changed().unwrap());
    assert_eq!(one.read(None, None).await.opened, None);
}

// [missions.chat]
#[tokio::test]
async fn the_edit_of_a_mission_waits_below_the_chat_that_proposed_it() {
    use vapor_proto::missions::{Edit, ROUTE, Request};

    let dir = crate::TempDir::new("below-mission");
    let state = state().with_home_dir(dir.to_path_buf());
    let one = Session::new(&state, "s1").await;
    let folder = Some(dir.to_str().unwrap().to_owned());
    let started = missions::start(&state, "docs".into(), "Check the examples.".into(), folder);
    let Ok(HomeReply::Started { id }) = started.await else {
        panic!("the mission didn't start");
    };
    let hint = one.hint().await;
    let proposal = Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            title: Some("Documentation".into()),
            ..Edit::default()
        },
    };
    let (status, _) = post(&state, wrapper(), &one.agent, ROUTE, &proposal).await;
    assert_eq!(status, StatusCode::OK);
    assert!(hint.has_changed().unwrap());
    let needs = one.read(None, None).await.needs;
    let allows = answers(&needs[0], Given::One("allow_once".into()));
    assert_eq!(one.act(allows).await, Ok(HomeReply::Done));
    let db = state.vapor_store().unwrap();
    let mission = db.mission_record(&id).unwrap().unwrap();
    assert_eq!(mission.title, "Documentation");
}

// [queue.first] [queue.changed] A draft below a client belongs to one live question.
// Only the person's screen should see the extra control, never the asking session.
#[tokio::test]
async fn a_write_in_below_a_client_can_reopen_in_needs_you() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let other = Session::new(&state, "s2").await;
    let id = one.vapor_ask("Which branch?").await;
    let original = one.read(None, None).await;
    let need = &original.needs[0];
    let mut report = json!(one.says(None, Some(&id)));
    report["writing"] = json!([{"need": id, "seen": need.seen, "revision": 7}]);
    let held = one.send(READ, &report).await.unwrap();
    assert_eq!(serde_json::from_slice::<Asks>(&held).unwrap(), original);
    let offered = queue(&state).remove(0);
    assert!(
        matches!(&offered.reply, wire::Reply::One { answers }
            if answers.last().is_some_and(|a| a.id == wire::EDIT_DRAFT)),
        "{offered:?}"
    );
    assert_ne!(offered.seen, need.seen);
    let read = HomeRequest::ReadAnswer {
        need: id.clone(),
        seen: offered.seen.clone(),
    };
    assert_eq!(one.act(read.clone()).await, Err(StatusCode::FORBIDDEN));
    assert_eq!(other.act(read).await, Err(StatusCode::FORBIDDEN));
    assert!(row(&state, &id).life.resolution.is_none());
    one.read(None, Some(&id)).await;
    assert_eq!(queue(&state), original.needs);
    assert!(matches!(
        carry_out(&state, answers(&offered, text("Old."))).await,
        HomeReply::Refused { .. }
    ));
    assert!(row(&state, &id).life.resolution.is_none());
}

// [queue.person-answers] [queue.answer-once] Exercise the wrapper poll and
// an active question hook all the way to the single tool receipt.
#[tokio::test]
async fn a_pane_draft_crosses_the_private_poll_only_for_an_open_editor() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let person = async {
        let original = until(&state, |ns| !ns.is_empty()).await.remove(0);
        let mut poll = one.says(None, Some(&original.id));
        poll.writing.push(vapor_proto::below::Writing {
            need: original.id.clone(),
            seen: original.seen.clone(),
            revision: 1,
        });
        let start = one.send(READ, &poll).await.unwrap();
        let shown: Asks = serde_json::from_slice(&start).unwrap();
        assert!(shown.fetch.is_none());
        assert_eq!(shown.needs, [original]);
        let q = queue(&state).remove(0);
        let wire::Reply::One { answers: choices } = &q.reply else {
            panic!()
        };
        assert_eq!(
            choices.iter().map(|a| a.label.as_str()).collect::<Vec<_>>(),
            ["Test", "Build", "Edit draft…"]
        );
        let read = super::super::read_answer(&state, q.id.clone(), q.seen.clone());
        let round_trip = async {
            poll.have = Some(shown.version);
            let bytes = one.send(READ, &poll).await.unwrap();
            let fetch = serde_json::from_slice::<Asks>(&bytes)
                .unwrap()
                .fetch
                .unwrap();
            assert_eq!(&fetch.writing, &poll.writing[0]);
            poll.have = None;
            poll.draft = Some(vapor_proto::below::Draft {
                request: fetch.request,
                text: wire::AnswerDraft("Use East".into()),
                picks: Vec::new(),
            });
            let bytes = one.send(READ, &poll).await.unwrap();
            assert!(!String::from_utf8(bytes).unwrap().contains("Use East"));
            assert!(
                !serde_json::to_string(&queue(&state))
                    .unwrap()
                    .contains("Use East")
            );
        };
        let (reply, ()) = tokio::join!(read, round_trip);
        assert_eq!(
            reply.unwrap(),
            HomeReply::PaneDraft {
                text: wire::AnswerDraft("Use East".into()),
                picks: vec![]
            }
        );
        assert_eq!(queue(&state), std::slice::from_ref(&q));
        let send = answers(&q, text("Use East and West"));
        assert_eq!(carry_out(&state, send.clone()).await, HomeReply::Done);
        assert!(matches!(
            carry_out(&state, send).await,
            HomeReply::Refused { .. }
        ));
        one.read(None, None).await;
        assert!(
            super::super::read_answer(&state, q.id, q.seen)
                .await
                .is_err()
        );
    };
    let ((status, heard), ()) = tokio::join!(one.client_asks("Which job?"), person);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(heard, br#"["Use East and West"]"#);
}

// [queue.answer-once] A previous hook or broker accepts only the named
// options. Do not mark a combined answer done if it would discard it.
#[tokio::test]
async fn a_native_write_in_requires_a_reader_that_accepts_text_with_checks() {
    use super::super::{OTHER, answer, wire};
    use vapor_notify::question::{ASK, OPENCODE, Selection};

    for (broker, custom) in [(false, false), (true, false), (false, true), (true, true)] {
        let state = state();
        let session = Session::on(
            &state,
            "many",
            if broker { "opencode" } else { "claude:work" },
            None,
        )
        .await;
        let field = json!({"prompt":"Which sizes?","labels":["Small","Large"],"many":true});
        let (token, base, body) = if broker {
            (
                session.token,
                OPENCODE,
                json!({"field":{"field":field,"staged":true}}),
            )
        } else {
            (session.agent, ASK, field)
        };
        let path = if custom {
            format!("{base}?with_text=1")
        } else {
            base.into()
        };
        let call = post(&state, wrapper(), &token, &path, &body);
        let person = async {
            let item = until(&state, |ns| !ns.is_empty()).await.remove(0);
            let wire::Reply::Several { answers } = &item.reply else {
                panic!("missing checkboxes")
            };
            assert_eq!(answers.last().unwrap().id == OTHER, custom);
            let edit = |picks: Vec<usize>, text: &str| Given::WithText {
                picks,
                text: text.into(),
            };
            let send = |given| answer(&state, item.id.clone(), item.seen.clone(), given);
            for bad in [
                edit(vec![2], "Medium"),
                edit(vec![0, 0], "Medium"),
                edit(vec![0], "Small"),
                edit(vec![0], " "),
            ] {
                assert!(send(bad).await.is_err());
            }
            let combined = edit(vec![1], "One,\nplus two");
            assert_eq!(send(combined).await.is_ok(), custom);
            if !custom {
                assert!(send(Given::Several(vec!["1".into()])).await.is_ok());
            }
        };
        let ((status, body), ()) = tokio::join!(call, person);
        assert_eq!(status, StatusCode::OK);
        let values = if broker {
            serde_json::from_slice::<Selection>(&body).unwrap().values
        } else {
            serde_json::from_slice::<Vec<String>>(&body).unwrap()
        };
        if custom {
            assert_eq!(values, ["Large", "One,\nplus two"]);
        } else {
            assert_eq!(values, ["Large"]);
        }
    }
}

// [queue.changed] Marking a draft must keep a staged OpenCode field
// with its review, and stale copies cannot take a newer field's place.
#[tokio::test(start_paused = true)]
async fn a_pane_draft_keeps_the_review_and_rejects_ambiguous_revisions() {
    use vapor_proto::below::{Writing, is_part_of_form, native_version};
    let state = state();
    let one = Session::new(&state, "s1").await;
    one.vapor_ask("Which branch?").await;
    let mut field = one.read(None, None).await.needs.remove(0);
    field.client = Some(wire::Client::OpenCode);
    field.id = "native-stage".into();
    field.seen = native_version(17, true);
    let below = &state.notifications().menus.below;
    let held = below.hold(&one.id, Vec::new(), INSTANCE.into());
    let revision = |revision| Writing {
        need: field.id.clone(),
        seen: field.seen.clone(),
        revision,
    };
    let offer = |edits: &[Writing]| {
        held.drafts(&state, std::slice::from_ref(&field), edits, None);
        let mut q = field.clone();
        below.offer(std::slice::from_mut(&mut q));
        q
    };
    let shown = offer(&[revision(1)]);
    assert_ne!(shown.seen, field.seen);
    assert!(is_part_of_form(&shown));
    assert_eq!(
        below.original(&field.id, shown.seen.clone()).unwrap(),
        field.seen
    );
    assert_eq!(offer(&[revision(1), revision(2)]), field);
    assert!(below.original(&field.id, shown.seen.clone()).is_err());
    let next = offer(&[revision(2)]);
    assert_ne!(shown.seen, next.seen);
    drop(held);
    advance(GAP).await;
    assert!(below.original(&field.id, next.seen).is_err());
}

// [queue.person-answers] A wrapper can answer the displayed question. It cannot
// solicit evidence or confirm a stale choice after the person did so on Home.
#[tokio::test]
async fn only_the_person_can_request_evidence_and_it_withdraws_the_pane_choices() {
    let state = state();
    let one = Session::new(&state, "s1").await;
    let request = json!({
        "request_id":"ask", "title":"Which layout?", "key":"layout",
        "decision":{"choices":["List","Grid"],"recommend":"Grid","consequence":"Fits eight rows."}
    });
    let route = "/v2/notifications/decision";
    let (status, _) = post(&state, wrapper(), &one.agent, route, &request).await;
    assert_eq!(status, StatusCode::OK);
    let question = one.read(None, None).await.needs.remove(0);
    assert!(question.decision.is_some());
    // The pane's draft can be copied without changing what the person reviews.
    let mut report = json!(one.says(None, Some(&question.id)));
    report["writing"] = json!([{"need":question.id, "seen":question.seen, "revision":7}]);
    one.send(READ, &report).await.unwrap();
    let reviewing = queue(&state).remove(0);
    assert_ne!(reviewing.seen, question.seen);
    assert!(matches!(&reviewing.reply, wire::Reply::One { answers }
        if answers.last().is_some_and(|a| a.id == wire::EDIT_DRAFT)));
    assert_eq!(json!(reviewing.decision)["original"], question.seen);
    let choice = answers(&question, Given::One("1".into()));
    let more = HomeRequest::RequestInfo {
        need: question.id.clone(),
        seen: question.seen.clone(),
        text: vapor_proto::home::AnswerDraft("At 80 columns?".into()),
    };
    let compare = HomeRequest::Compare {
        need: question.id.clone(),
        seen: question.seen.clone(),
    };
    for act in [compare, more.clone()] {
        assert_eq!(one.act(act.clone()).await, Err(StatusCode::FORBIDDEN));
        for token in [one.agent.as_str(), one.token.as_str(), "person"] {
            assert_eq!(
                post(&state, wrapper(), token, wire::ACT, &act).await.0,
                StatusCode::FORBIDDEN
            );
        }
    }
    let (status, result) = post(&state, OUTSIDE, "person", wire::ACT, &more).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<HomeReply>(&result).unwrap(),
        HomeReply::Done
    );
    assert!(one.read(None, None).await.needs.is_empty());
    assert_eq!(one.act(choice).await, Err(StatusCode::FORBIDDEN));
    let polled = one.hears(&question.id).await;
    assert_eq!(polled["info_requested"], true);
    assert!(polled["resolution"].is_null());
    assert!(queue(&state)[0].waiting_for_info());
}
