// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::cell::Cell;

use axum::body::Body;
use axum::http::Request as HttpRequest;
use tower::ServiceExt;
use vapor_core::RoutingPolicy;
use vapor_events::Timestamp;
use vapor_events::attention::{Ask, Ending, Presentation, Purpose, Standing};
use vapor_events::presence::{Reading, State as P};

use super::{Holder, Line, Refusal, decide};
use crate::state::DaemonState;

fn ask(purpose: Purpose) -> Ask {
    Ask {
        purpose: Some(purpose),
        wait_secs: Some(60),
        ..Ask::default()
    }
}

struct Ids(Cell<u32>);

impl Ids {
    fn next(&self) -> String {
        self.0.set(self.0.get() + 1);
        format!("att_{}", self.0.get())
    }
}

fn all_alive(_: &Holder) -> bool {
    true
}

fn standing(line: &Line, id: &str) -> (Standing, Option<Presentation>, Option<Ending>) {
    let a = line.answer(id, P::Available).unwrap();
    (a.state, a.presentation, a.ended)
}

// spec[verify person.attention.away]
// spec[verify person.attention.call]
// spec[verify person.attention.watching]
// spec[verify person.attention.typing]
// spec[verify person.attention.override]
// spec[verify person.attention.unknown]
#[test]
fn presence_decides_how_the_head_shows() {
    use Presentation::*;
    for (presence, expected) in [
        (P::Away, None),
        (P::OnCall, Some(Behind)),
        (P::Sharing, Some(Behind)),
        (P::Watching, Some(NoFocus)),
        (P::Typing, None),
        (P::Idle, Some(Front)),
        (P::Available, Some(Front)),
        (P::Unknown, Some(Front)),
    ] {
        assert_eq!(decide(presence, false, 0), expected, "{presence}");
        assert_eq!(
            decide(presence, true, 0),
            Some(Front),
            "{presence} overridden"
        );
    }
    assert_eq!(decide(P::Typing, false, 7_999), None);
    assert_eq!(decide(P::Typing, false, 8_000), Some(NoFocus));
}

// spec[verify person.attention.one-holder]
// spec[verify person.attention.order]
// spec[verify person.attention.ends]
// spec[verify person.attention.next]
// spec[verify person.attention.request]
// spec[verify person.attention.override-waits]
#[test]
fn one_holder_at_a_time_urgent_first_then_arrival() {
    let ids = Ids(Cell::new(0));
    let mut line = Line::default();
    let a = line
        .ask(&ask(Purpose::Window), Holder::default(), || ids.next(), 0)
        .unwrap();
    let b = line
        .ask(&ask(Purpose::Question), Holder::default(), || ids.next(), 1)
        .unwrap();
    let urgent = Ask {
        urgent: true,
        ..ask(Purpose::Approval)
    };
    assert!(line.step(2, P::Available, &all_alive));
    assert_eq!(standing(&line, &a).0, Standing::Held);
    let c = line
        .ask(&urgent, Holder::default(), || ids.next(), 3)
        .unwrap();
    assert!(
        !line.step(4, P::Available, &all_alive),
        "one holder at a time, even for urgent"
    );
    assert_eq!(
        line.answer(&b, P::Available).unwrap().ahead,
        2,
        "the holder and the urgent one"
    );
    assert_eq!(line.answer(&c, P::Available).unwrap().ahead, 1);
    let view = line.view(P::Available);
    assert_eq!(view.holder.unwrap().id, a);
    assert_eq!(
        view.waiting
            .iter()
            .map(|l| l.id.as_str())
            .collect::<Vec<_>>(),
        [c.as_str(), b.as_str()]
    );

    assert_eq!(line.release(&a), Ok(true));
    assert_eq!(
        standing(&line, &a),
        (Standing::Ended, None, Some(Ending::Released))
    );
    assert!(line.step(5, P::Available, &all_alive));
    assert_eq!(standing(&line, &c).0, Standing::Held, "urgent goes ahead");
    assert_eq!(line.release(&c), Ok(true));
    assert_eq!(
        line.release(&c),
        Ok(false),
        "releasing twice changes nothing"
    );
    line.step(6, P::Available, &all_alive);
    assert_eq!(standing(&line, &b).0, Standing::Held);
    assert_eq!(line.release("att_missing"), Err(Refusal::Unknown));
}

// spec[verify person.attention.ends]
// spec[verify person.attention.renew]
#[test]
fn a_hold_expires_unless_renewed_and_ends_when_its_holder_exits() {
    let ids = Ids(Cell::new(0));
    let mut line = Line::default();
    let short = Ask {
        hold_secs: Some(10),
        ..ask(Purpose::Window)
    };
    let a = line
        .ask(&short, Holder::default(), || ids.next(), 0)
        .unwrap();
    line.step(0, P::Available, &all_alive);
    assert_eq!(
        line.answer(&a, P::Available).unwrap().expires_at,
        Some(Timestamp::from_millis(10_000))
    );
    let again = Ask {
        id: Some(a.clone()),
        ..Ask::default()
    };
    assert_eq!(
        line.ask(&again, Holder::default(), || ids.next(), 9_000),
        Ok(a.clone())
    );
    line.step(10_000, P::Available, &all_alive);
    assert_eq!(standing(&line, &a).0, Standing::Held, "renewed");
    line.step(19_000, P::Available, &all_alive);
    assert_eq!(standing(&line, &a).2, Some(Ending::Expired));

    let pid = Holder {
        pid: Some(42),
        session: None,
    };
    let b = line
        .ask(&ask(Purpose::Window), pid, || ids.next(), 20_000)
        .unwrap();
    line.step(20_000, P::Available, &all_alive);
    assert_eq!(standing(&line, &b).0, Standing::Held);
    line.step(20_250, P::Available, &|h: &Holder| h.pid != Some(42));
    assert_eq!(standing(&line, &b).2, Some(Ending::HolderExited));
}

// spec[verify person.attention.abandoned]
#[test]
fn a_waiting_request_nobody_asks_about_ends() {
    let ids = Ids(Cell::new(0));
    let mut line = Line::default();
    let a = line
        .ask(&ask(Purpose::Window), Holder::default(), || ids.next(), 0)
        .unwrap();
    let quick = Ask {
        wait_secs: Some(0),
        ..ask(Purpose::Question)
    };
    let b = line
        .ask(&quick, Holder::default(), || ids.next(), 0)
        .unwrap();
    line.step(0, P::Available, &all_alive);
    line.step(15_000, P::Available, &all_alive);
    assert_eq!(
        standing(&line, &b).0,
        Standing::Waiting,
        "fifteen seconds of grace"
    );
    line.step(15_001, P::Available, &all_alive);
    assert_eq!(standing(&line, &b).2, Some(Ending::Abandoned));
    assert_eq!(
        standing(&line, &a).0,
        Standing::Held,
        "a hold is not abandoned"
    );
}

// spec[verify person.attention.away]
// spec[verify person.attention.typing]
// spec[verify person.attention.override]
#[test]
fn the_line_waits_while_away_and_for_a_typing_pause() {
    let ids = Ids(Cell::new(0));
    let mut line = Line::default();
    let a = line
        .ask(&ask(Purpose::Window), Holder::default(), || ids.next(), 0)
        .unwrap();
    line.step(0, P::Away, &all_alive);
    assert_eq!(standing(&line, &a).0, Standing::Waiting);
    line.step(1_000, P::Typing, &all_alive);
    line.step(2_000, P::Typing, &all_alive);
    assert_eq!(standing(&line, &a).0, Standing::Waiting);
    line.step(2_500, P::Available, &all_alive);
    assert_eq!(
        standing(&line, &a),
        (Standing::Held, Some(Presentation::Front), None)
    );

    // Typing that never pauses: granted without focus after 8 seconds at the head,
    // counted from when it reached the head, not from when it arrived.
    let b = line
        .ask(
            &ask(Purpose::Window),
            Holder::default(),
            || ids.next(),
            3_000,
        )
        .unwrap();
    line.step(9_000, P::Typing, &all_alive);
    line.release(&a).unwrap();
    for t in (10_000..18_000).step_by(250) {
        line.step(t, P::Typing, &all_alive);
        assert_eq!(standing(&line, &b).0, Standing::Waiting, "{t}");
    }
    line.step(18_000, P::Typing, &all_alive);
    assert_eq!(
        standing(&line, &b),
        (Standing::Held, Some(Presentation::NoFocus), None)
    );
    line.release(&b).unwrap();

    for (urgent, now) in [(true, false), (false, true)] {
        let c = line
            .ask(
                &Ask {
                    urgent,
                    now,
                    ..ask(Purpose::Approval)
                },
                Holder::default(),
                || ids.next(),
                20_000,
            )
            .unwrap();
        line.step(20_000, P::Away, &all_alive);
        assert_eq!(
            standing(&line, &c),
            (Standing::Held, Some(Presentation::Front), None)
        );
        line.release(&c).unwrap();
    }
}

// spec[verify person.attention.purposes]
#[test]
fn bad_requests_are_refused() {
    let ids = Ids(Cell::new(0));
    let mut line = Line::default();
    for bad in [
        Ask::default(),
        Ask {
            hold_secs: Some(0),
            ..ask(Purpose::Window)
        },
        Ask {
            hold_secs: Some(601),
            ..ask(Purpose::Window)
        },
        Ask {
            wait_secs: Some(61),
            ..ask(Purpose::Window)
        },
    ] {
        assert!(
            matches!(
                line.ask(&bad, Holder::default(), || ids.next(), 0),
                Err(Refusal::Bad(_))
            ),
            "{bad:?}"
        );
    }
    let unknown = Ask {
        id: Some("att_x".into()),
        ..Ask::default()
    };
    assert_eq!(
        line.ask(&unknown, Holder::default(), || ids.next(), 0),
        Err(Refusal::Unknown)
    );
    assert!(serde_json::from_str::<Ask>(r#"{"purpose":"nap"}"#).is_err());
}

fn reading(state: P) -> Reading {
    Reading {
        state,
        since: Timestamp::from_millis(1_000),
        sampled_at: Timestamp::from_millis(2_000),
        unread: vec![],
    }
}

async fn send(
    app: &axum::Router,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, serde_json::Value) {
    let mut request = HttpRequest::builder().method(method).uri(path);
    if method == "POST" {
        request = request
            .header("content-type", "application/json")
            .header("authorization", "Bearer t");
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn the_routes_take_wait_and_release() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.set_local_token("t".into());
    state.presence().publish(reading(P::OnCall));
    let app = crate::http::router(state.clone());
    let (status, first) = send(&app, "POST", "/v2/attention", r#"{"purpose":"window"}"#).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["state"], "held");
    assert_eq!(first["presentation"], "behind");
    assert_eq!(first["presence"], "on_call");
    let id = first["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("att_"));

    let (_, second) = send(
        &app,
        "POST",
        "/v2/attention",
        r#"{"purpose":"question","wait_secs":0}"#,
    )
    .await;
    assert_eq!(
        (second["state"].as_str(), second["ahead"].as_u64()),
        (Some("waiting"), Some(1))
    );
    let waiter = tokio::spawn({
        let app = app.clone();
        let body = format!(
            r#"{{"id":"{}","wait_secs":30}}"#,
            second["id"].as_str().unwrap()
        );
        async move { send(&app, "POST", "/v2/attention", &body).await }
    });
    tokio::task::yield_now().await;
    let (_, listed) = send(&app, "GET", "/v2/attention", "").await;
    assert_eq!(listed["holder"]["id"], id.as_str());
    assert_eq!(listed["waiting"].as_array().unwrap().len(), 1);

    let (status, released) = send(&app, "POST", &format!("/v2/attention/{id}/release"), "{}").await;
    assert_eq!(
        (status, released["ended"].as_str()),
        (200, Some("released"))
    );
    let (status, granted) = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
        .await
        .expect("the release hands the turn to the next in line")
        .unwrap();
    assert_eq!((status, granted["state"].as_str()), (200, Some("held")));

    for (path, body, code) in [
        ("/v2/attention", r#"{"purpose":"nap"}"#, 400),
        ("/v2/attention", r#"{"purpose":"window","app":"x"}"#, 400),
        ("/v2/attention", r#"{"id":"att_missing"}"#, 404),
        ("/v2/attention/att_missing/release", "{}", 404),
    ] {
        assert_eq!(
            send(&app, "POST", path, body).await.0,
            code,
            "{path} {body}"
        );
    }
}

// spec[verify person.attention.stays-on-host]
#[tokio::test]
async fn attention_never_reaches_the_relay() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let relay = crate::http::relay_router(state);
    for (method, path) in [
        ("GET", "/v2/attention"),
        ("POST", "/v2/attention"),
        ("POST", "/v2/attention/att_0123456789abcdef/release"),
    ] {
        let body = (method == "POST").then(|| serde_json::json!({"purpose":"window"}));
        let (status, _) = crate::relay::execute_rpc(&relay, method, path, body).await;
        assert!(matches!(status, 403 | 404), "{method} {path}: {status}");
    }
}

#[test]
fn a_session_touches_only_its_own_requests() {
    let ids = Ids(Cell::new(0));
    let mut line = Line::default();
    let mine = Holder {
        pid: None,
        session: Some("task-a".into()),
    };
    let theirs = Holder {
        pid: None,
        session: Some("task-b".into()),
    };
    let id = line
        .ask(&ask(Purpose::Window), mine.clone(), || ids.next(), 0)
        .unwrap();
    let renew = Ask {
        id: Some(id.clone()),
        ..Ask::default()
    };
    assert_eq!(
        line.ask(&renew, theirs.clone(), || ids.next(), 1),
        Err(Refusal::NotYours)
    );
    assert_eq!(line.release_by(&id, &theirs), Err(Refusal::NotYours));
    assert_eq!(
        line.ask(&renew, mine.clone(), || ids.next(), 1),
        Ok(id.clone())
    );
    // The person may release any request.
    assert_eq!(line.release_by(&id, &Holder::default()), Ok(true));
    assert_eq!(standing(&line, &id).2, Some(Ending::Released));
}

// spec[verify person.ask.quiet-when-held]
#[test]
fn another_programs_turn_quiets_a_question() {
    let held = |purpose: Purpose, session: Option<&str>| {
        let mut line = Line::default();
        let holder = Holder {
            pid: None,
            session: session.map(str::to_owned),
        };
        line.ask(&ask(purpose), holder, || "att_h".into(), 0)
            .unwrap();
        line.step(0, P::Available, &all_alive);
        line
    };
    assert!(!Line::default().busy_for(None), "nobody holds the turn");
    assert!(
        !held(Purpose::Window, Some("a")).busy_for(Some("a")),
        "its own session"
    );
    assert!(held(Purpose::Window, Some("a")).busy_for(Some("b")));
    assert!(held(Purpose::Window, Some("a")).busy_for(None));
    assert!(held(Purpose::Window, None).busy_for(Some("a")));
    // Two of the person's programs: a window turn quiets a question, while a
    // question turn is the asker's own.
    assert!(held(Purpose::Window, None).busy_for(None));
    assert!(held(Purpose::Approval, None).busy_for(None));
    assert!(!held(Purpose::Question, None).busy_for(None));
}

#[tokio::test]
async fn a_wrapper_token_neither_asks_nor_releases() {
    use crate::tokens::Writer;
    use axum::Extension;
    use axum::extract::{Path, State as AxumState};
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let wrapper = || {
        Some(Extension(Writer::Wrapper {
            session: "s1".into(),
        }))
    };
    let response = super::take(
        AxumState(state.clone()),
        wrapper(),
        axum::body::Bytes::from_static(br#"{"purpose":"window"}"#),
    )
    .await;
    assert_eq!(response.status().as_u16(), 403);
    let id = state
        .attention()
        .lock()
        .ask(
            &ask(Purpose::Window),
            Holder::default(),
            || "att_1".into(),
            0,
        )
        .unwrap();
    let response = super::release(AxumState(state.clone()), wrapper(), Path(id.clone())).await;
    assert_eq!(response.status().as_u16(), 403);
    let response = super::release(
        AxumState(state.clone()),
        Some(Extension(Writer::Session {
            session: "someone-else".into(),
        })),
        Path(id.clone()),
    )
    .await;
    assert_eq!(response.status().as_u16(), 403, "another session's request");
    let response = super::release(AxumState(state), None, Path(id)).await;
    assert_eq!(response.status().as_u16(), 200);
}

#[tokio::test]
async fn an_unknown_session_holds_until_its_pid_or_expiry() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let stranger = Holder {
        pid: None,
        session: Some("no-such-session".into()),
    };
    assert!(super::alive(&state, &stranger));
    let gone = Holder {
        pid: Some(u32::MAX),
        session: Some("no-such-session".into()),
    };
    assert!(!super::alive(&state, &gone));
}
