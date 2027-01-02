// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;

fn go(screen: &mut Screen, state: &mut State, to: impl FnOnce(u64) -> Intent) {
    state.handle(screen, to(state.frame)).unwrap();
    state.update(screen);
}

fn page(n: u8) -> impl FnOnce(u64) -> Intent {
    move |frame| Intent::Browse { frame, page: n }
}

fn session(id: &str) -> impl FnOnce(u64) -> Intent {
    move |frame| Intent::Read {
        frame,
        session: Some(id.to_owned()),
    }
}

fn back(frame: u64) -> Intent {
    Intent::Travel {
        frame,
        forward: false,
    }
}

fn forward(frame: u64) -> Intent {
    Intent::Travel {
        frame,
        forward: true,
    }
}

fn keys(state: &State) -> (u64, Option<u64>, Option<u64>) {
    let b = &state.view.as_ref().unwrap().visits;
    (b.current, b.back, b.forward)
}

// [sessions.open] [screen.guard]
#[test]
fn moving_both_ways_preserves_the_draft_and_drops_only_the_abandoned_branch() {
    let (mut screen, mut state) = open();
    let initial = keys(&state).0;
    assert_ne!(initial, 0);
    assert_eq!(keys(&state), (initial, None, None));
    replace(&mut screen, &mut state, 0, 0, "Return ☕");
    let revision = state.revision;
    go(&mut screen, &mut state, session("s0"));
    let answer = keys(&state).0;
    assert_ne!(answer, initial);
    go(&mut screen, &mut state, page(2));
    let activity = keys(&state).0;
    go(&mut screen, &mut state, page(5));
    let before = state.frame;
    let usage = keys(&state).0;
    go(&mut screen, &mut state, back);
    assert_eq!(keys(&state), (activity, Some(answer), Some(usage)));
    assert!(state.handle(&mut screen, back(before)).is_err());
    assert_eq!(state.page, 2);
    assert_eq!(state.selected.as_deref(), Some("s0"));
    go(&mut screen, &mut state, back);
    assert_eq!(state.page, 1);
    go(&mut screen, &mut state, forward);
    assert_eq!(state.page, 2);
    go(&mut screen, &mut state, page(2));
    assert_eq!(keys(&state).2, Some(usage));
    go(&mut screen, &mut state, page(7));
    assert!(state.handle(&mut screen, forward(state.frame)).is_err());
    assert_eq!(state.revision, revision);
    assert_eq!(state.view.as_ref().unwrap().draft.text, "Return ☕");
}

// [sessions.open] Deleted rows, or replacements with the same name,
// never take a history entry away from the original session.
#[test]
fn hidden_or_replaced_sessions_cannot_reuse_the_old_button() {
    for removed in [true, false] {
        let (mut screen, mut state) = open();
        go(&mut screen, &mut state, page(7));
        go(&mut screen, &mut state, session("s0"));
        go(&mut screen, &mut state, page(5));
        let frame = state.frame;
        if removed {
            screen.home.sessions.retain(|s| s.id != "s0");
        } else {
            screen
                .home
                .sessions
                .iter_mut()
                .find(|s| s.id == "s0")
                .unwrap()
                .started += 1;
        }
        assert!(state.handle(&mut screen, back(frame)).is_err());
        state.update(&mut screen);
        go(&mut screen, &mut state, back);
        assert_eq!(state.page, 7);
        go(&mut screen, &mut state, forward);
        assert_eq!(state.page, 5);
    }
}

// [queue.changed] [queue.person-answers]
#[test]
fn returning_to_a_request_checks_the_exact_version_and_never_answers() {
    let (mut screen, mut state) = open();
    go(&mut screen, &mut state, page(3));
    let index = state
        .view
        .as_ref()
        .unwrap()
        .requests
        .iter()
        .position(|r| !r.selected)
        .unwrap();
    go(&mut screen, &mut state, |frame| Intent::Request {
        frame,
        index,
    });
    let selected = state.view.as_ref().unwrap().requests[index].version.clone();
    go(&mut screen, &mut state, page(7));
    go(&mut screen, &mut state, back);
    assert_eq!(state.page, 3);
    assert!(
        state
            .view
            .as_ref()
            .unwrap()
            .requests
            .iter()
            .any(|n| n.selected && n.version == selected)
    );
    go(&mut screen, &mut state, forward);
    let target = keys(&state).1;
    screen
        .home
        .needs
        .iter_mut()
        .find(|n| queue::is(n, &selected))
        .unwrap()
        .seen
        .push('x');
    assert!(state.handle(&mut screen, back(state.frame)).is_err());
    state.update(&mut screen);
    assert_ne!(keys(&state).1, target);
    assert!(state.review.is_none());
    assert!(
        !screen
            .effects()
            .iter()
            .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Answer { .. })))
    );
}

// [screen.guard] Bound the in-memory list. A reconnect starts with no routes.
#[test]
fn sixteen_stops_per_direction_and_no_history_after_reconnect() {
    let (mut screen, mut state) = open();
    for n in 0..56 {
        go(
            &mut screen,
            &mut state,
            page(if n % 2 == 0 { 5 } else { 7 }),
        );
    }
    for _ in 0..16 {
        go(&mut screen, &mut state, back);
    }
    assert!(keys(&state).1.is_none());
    assert!(keys(&state).2.is_some());
    let before = keys(&state).0;
    let all = screen.home.clone();
    screen.missed_feed();
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(all))), screen.ms);
    state.update(&mut screen);
    assert_ne!(keys(&state).0, before);
    assert_eq!((keys(&state).1, keys(&state).2), (None, None));
    assert!(state.handle(&mut screen, forward(state.frame)).is_err());
}
