// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;
use vapor_core::RoutingPolicy;
use vapor_events::Timestamp;
use vapor_events::presence::{Reading, Signal, State};
use vapor_os::presence::{DeviceFacts, FastFacts};
use vapor_store::EventFilter;

use super::{SETTLE, Tracker, classify, record};
use crate::state::DaemonState;

/// A person at an unlocked Mac who last typed a minute ago, with nothing on.
fn present() -> FastFacts {
    FastFacts {
        gui: Some(true),
        locked: Some(false),
        on_console: Some(true),
        key_idle: Some(Duration::from_secs(60)),
        input_idle: Some(Duration::from_secs(60)),
        displays_online: Some(1),
        displays_awake: Some(1),
    }
}

fn quiet() -> DeviceFacts {
    DeviceFacts {
        microphone: Some(false),
        camera: Some(false),
        screen_sharing: Some(false),
        video: Some(false),
    }
}

fn state_of(fast: FastFacts, devices: DeviceFacts) -> State {
    classify(true, &fast, &devices).0
}

// spec[verify person.presence.precedence]
// spec[verify person.presence.away]
// spec[verify person.presence.on-call]
// spec[verify person.presence.sharing]
// spec[verify person.presence.watching]
// spec[verify person.presence.typing]
// spec[verify person.presence.idle]
#[test]
fn each_state_holds_and_the_first_wins() {
    assert_eq!(state_of(present(), quiet()), State::Available);
    let all_busy = DeviceFacts {
        microphone: Some(true),
        camera: Some(true),
        screen_sharing: Some(true),
        video: Some(true),
    };
    let typing = FastFacts {
        key_idle: Some(Duration::from_millis(200)),
        input_idle: Some(Duration::from_millis(200)),
        ..present()
    };
    // Away beats a call, a call beats sharing, and so on down the list.
    let locked = FastFacts {
        locked: Some(true),
        ..typing
    };
    assert_eq!(state_of(locked, all_busy), State::Away);
    for away in [
        FastFacts {
            on_console: Some(false),
            ..present()
        },
        FastFacts {
            displays_online: Some(0),
            displays_awake: Some(0),
            ..present()
        },
        FastFacts {
            displays_awake: Some(0),
            ..present()
        },
    ] {
        assert_eq!(state_of(away, quiet()), State::Away, "{away:?}");
    }
    assert_eq!(state_of(typing, all_busy), State::OnCall);
    let camera = DeviceFacts {
        camera: Some(true),
        ..quiet()
    };
    assert_eq!(state_of(present(), camera), State::OnCall);
    let sharing = DeviceFacts {
        screen_sharing: Some(true),
        video: Some(true),
        ..quiet()
    };
    assert_eq!(state_of(typing, sharing), State::Sharing);
    let video = DeviceFacts {
        video: Some(true),
        ..quiet()
    };
    assert_eq!(state_of(typing, video), State::Watching);
    assert_eq!(state_of(typing, quiet()), State::Typing);
    let paused = FastFacts {
        key_idle: Some(Duration::from_millis(1_500)),
        ..typing
    };
    assert_eq!(
        state_of(paused, quiet()),
        State::Available,
        "the pause ends typing"
    );
    let away_from_keys = FastFacts {
        key_idle: Some(Duration::from_secs(300)),
        input_idle: Some(Duration::from_secs(300)),
        ..present()
    };
    assert_eq!(state_of(away_from_keys, quiet()), State::Idle);
    let mouse = FastFacts {
        key_idle: Some(Duration::from_secs(900)),
        input_idle: Some(Duration::from_secs(10)),
        ..present()
    };
    assert_eq!(
        state_of(mouse, quiet()),
        State::Available,
        "the mouse counts"
    );
}

// spec[verify person.presence.unread-is-busy]
#[test]
fn an_unread_busy_probe_counts_as_present_and_is_named() {
    let (state, unread) = classify(
        true,
        &present(),
        &DeviceFacts {
            microphone: None,
            ..quiet()
        },
    );
    assert_eq!(state, State::OnCall);
    assert_eq!(unread, [Signal::Microphone]);
    let (state, unread) = classify(true, &present(), &DeviceFacts::default());
    assert_eq!(
        state,
        State::OnCall,
        "a stalled device reader is not available"
    );
    assert_eq!(
        unread,
        [
            Signal::Microphone,
            Signal::Camera,
            Signal::ScreenSharing,
            Signal::Video
        ]
    );
    let sharing = DeviceFacts {
        screen_sharing: None,
        ..quiet()
    };
    assert_eq!(state_of(present(), sharing), State::Sharing);
    let video = DeviceFacts {
        video: None,
        ..quiet()
    };
    assert_eq!(state_of(present(), video), State::Watching);
    let keys = FastFacts {
        key_idle: None,
        input_idle: None,
        ..present()
    };
    let (state, unread) = classify(true, &keys, &quiet());
    assert_eq!(state, State::Typing);
    assert_eq!(unread, [Signal::Input]);
    // An unread lock is not a reason to call the person away.
    let lock = FastFacts {
        locked: None,
        ..present()
    };
    assert_eq!(
        classify(true, &lock, &quiet()),
        (State::Available, vec![Signal::Session])
    );
}

// spec[verify person.presence.unknown]
#[test]
fn no_session_or_no_probe_reads_unknown() {
    let no_gui = FastFacts {
        gui: Some(false),
        ..FastFacts::default()
    };
    for (supported, fast) in [
        (true, no_gui),
        (true, FastFacts::default()),
        (false, present()),
    ] {
        assert_eq!(
            classify(supported, &fast, &quiet()),
            (State::Unknown, vec![Signal::Session]),
            "{supported} {fast:?}"
        );
    }
}

fn at(ms: u64) -> Timestamp {
    Timestamp::from_millis(ms)
}

// spec[verify person.presence.change-event]
// spec[verify person.presence.settle]
#[test]
fn a_change_is_recorded_once_it_settles_and_a_burst_records_nothing() {
    let settle = SETTLE.as_millis() as u64;
    let mut tracker = Tracker::default();
    let (reading, change) = tracker.observe(State::Available, vec![], at(1_000));
    assert_eq!(reading.since, at(1_000));
    assert!(change.is_none(), "not settled yet");
    let (_, change) = tracker.observe(State::Available, vec![], at(1_000 + settle));
    let change = change.expect("settled");
    assert_eq!(
        (change.state, change.since, change.previous),
        (State::Available, at(1_000), None)
    );
    assert!(
        tracker
            .observe(State::Available, vec![], at(2_000 + settle))
            .1
            .is_none(),
        "recorded once"
    );
    // Two seconds of typing: the reading shows it, the log does not.
    let (reading, change) = tracker.observe(State::Typing, vec![], at(30_000));
    assert_eq!((reading.state, reading.since), (State::Typing, at(30_000)));
    assert!(change.is_none());
    let (reading, change) = tracker.observe(State::Available, vec![], at(32_000));
    assert_eq!(reading.since, at(32_000), "the state began again");
    assert!(change.is_none());
    assert!(
        tracker
            .observe(State::Available, vec![], at(32_000 + settle))
            .1
            .is_none(),
        "back to the state last recorded: nothing to record"
    );
    // A call that lasts is recorded with the state before it.
    tracker.observe(State::OnCall, vec![], at(100_000));
    let change = tracker
        .observe(State::OnCall, vec![], at(100_000 + settle))
        .1
        .expect("settled");
    assert_eq!(
        (change.state, change.since, change.previous),
        (State::OnCall, at(100_000), Some(State::Available))
    );
}

fn reading(state: State) -> Reading {
    Reading {
        state,
        since: at(1_000),
        sampled_at: at(2_000),
        unread: vec![],
    }
}

async fn get(app: &axum::Router, path: &str) -> (u16, serde_json::Value) {
    let response = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

// spec[verify person.presence.one-reading]
// spec[verify person.presence.coarse]
// spec[verify person.presence.fields]
#[tokio::test]
async fn the_route_serves_only_the_coarse_reading() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let app = crate::http::router(state.clone());
    let (status, body) = get(&app, "/v2/presence").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "unknown", "before the sampler runs");
    state.presence().publish(Reading {
        unread: vec![Signal::Camera],
        ..reading(State::OnCall)
    });
    let (status, body) = get(&app, "/v2/presence").await;
    assert_eq!(status, 200);
    assert_eq!(
        body,
        serde_json::json!({
            "state": "on_call",
            "since": "1970-01-01T00:00:01.000Z",
            "sampled_at": "1970-01-01T00:00:02.000Z",
            "unread": ["camera"],
        })
    );
    for bad in [
        "/v2/presence?until=busy",
        "/v2/presence?wait=5",
        "/v2/presence?until=available&wait=61",
        "/v2/presence?until=available&wait=x",
        "/v2/presence?pid=1",
        "/v2/presence?until=idle&until=away",
        "/v2/presence?wait=1&wait=2",
    ] {
        assert_eq!(get(&app, bad).await.0, 400, "{bad}");
    }
}

// spec[verify person.presence.wait]
#[tokio::test]
async fn a_wait_answers_when_the_state_arrives_or_at_its_limit() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let app = crate::http::router(state.clone());
    state.presence().publish(reading(State::Typing));
    let (_, body) = get(&app, "/v2/presence?until=available,idle&wait=0").await;
    assert_eq!(body["state"], "typing", "wait=0 answers at once");
    let (_, body) = get(&app, "/v2/presence?until=typing&wait=30").await;
    assert_eq!(body["state"], "typing", "already there");

    let waiter = tokio::spawn({
        let app = app.clone();
        async move { get(&app, "/v2/presence?until=available%2Cidle&wait=30").await }
    });
    tokio::task::yield_now().await;
    state.presence().publish(reading(State::OnCall));
    tokio::task::yield_now().await;
    assert!(!waiter.is_finished(), "a call is not available");
    state.presence().publish(reading(State::Idle));
    let (status, body) = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("the wait ends when the state arrives")
        .unwrap();
    assert_eq!((status, body["state"].as_str()), (200, Some("idle")));
}

#[tokio::test(start_paused = true)]
async fn a_wait_ends_at_its_limit_with_the_state_then() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let app = crate::http::router(state.clone());
    state.presence().publish(reading(State::Away));
    let (status, body) = get(&app, "/v2/presence?until=available&wait=2").await;
    assert_eq!((status, body["state"].as_str()), (200, Some("away")));
}

// spec[verify person.presence.stays-on-host]
#[tokio::test]
async fn presence_never_reaches_the_relay() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.presence().publish(reading(State::Available));
    let relay = crate::http::relay_router(state);
    for path in ["/v2/presence", "/v2/presence?until=available&wait=1"] {
        let (status, _) = crate::relay::execute_rpc(&relay, "GET", path, None).await;
        assert_ne!(status, 200, "{path}");
        let direct = relay
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status();
        assert_ne!(direct.as_u16(), 200, "{path}");
    }
}

#[tokio::test]
async fn change_events_stay_off_other_listeners() {
    use crate::events_v2::HostRule;
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let mut tracker = Tracker::default();
    tracker.observe(State::Watching, vec![], at(5_000));
    let change = tracker
        .observe(
            State::Watching,
            vec![],
            at(5_000 + SETTLE.as_millis() as u64),
        )
        .1
        .unwrap();
    record(&state, &change);
    let presence = format!("\"{}\"", vapor_events::presence::CHANGED);
    for (rule, host, seen) in [
        (HostRule::Socket, None, true),
        (HostRule::Loopback(7845), Some("127.0.0.1:7845"), true),
        (HostRule::Remote, Some("10.0.0.2:7845"), false),
    ] {
        let router = crate::events_v2::routes(state.clone(), rule, None).with_state(state.clone());
        let mut request = Request::get("/events?after=0");
        if let Some(host) = host {
            request = request.header("host", host);
        }
        let response = router
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{rule:?}");
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let text = page["events"].to_string();
        assert_eq!(text.contains(&presence), seen, "{rule:?}: {text}");
        assert!(page["next"].as_u64().unwrap() > 0, "{rule:?}");
    }
}

#[test]
fn a_settled_change_lands_in_the_log_as_a_host_event() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let mut tracker = Tracker::default();
    tracker.observe(State::Watching, vec![], at(5_000));
    let change = tracker
        .observe(
            State::Watching,
            vec![],
            at(5_000 + SETTLE.as_millis() as u64),
        )
        .1
        .unwrap();
    record(&state, &change);
    let page = state
        .vapor_store()
        .unwrap()
        .events_after(&state.host_id().0, 0, 10, &EventFilter::default())
        .unwrap();
    let event = page
        .events
        .iter()
        .find(|e| e.event_type.as_str() == vapor_events::presence::CHANGED)
        .expect("recorded");
    assert_eq!(
        event.subject.to_string(),
        format!("host/{}", state.host_id().0)
    );
    assert_eq!(event.time, at(5_000));
    assert_eq!(
        event.data,
        serde_json::json!({ "state": "watching", "since": "1970-01-01T00:00:05.000Z" })
    );
}
