// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;

fn select(screen: &mut Screen, state: &mut State, id: &str) {
    state
        .handle(
            screen,
            Intent::Read {
                frame: state.frame,
                session: Some(id.into()),
            },
        )
        .unwrap();
    state.update(screen);
}

fn ordinary(screen: &Screen, state: &State) -> Vec<String> {
    state
        .view
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .filter_map(|row| {
            let s = screen.home.session(&row.id)?;
            (!matches!(s.state, SessionState::Closed | SessionState::NeedsYou)
                && tiles::need(s, &screen.home).is_none())
            .then(|| row.id.clone())
        })
        .collect()
}

// [screen.guard] [sessions.open] A reference has a live status, no editor, no
// actionable links, and no second claim to the watch or the answer.
#[test]
fn pinning_leaves_the_draft_and_following_selection_alone() {
    let (mut screen, mut state) = open();
    let ids = ordinary(&screen, &state);
    select(&mut screen, &mut state, &ids[0]);
    let original = state.revision;
    let source = state.frame;
    assert!(state.view.as_ref().unwrap().pinnable);
    state
        .handle(&mut screen, Intent::Pin { frame: source })
        .unwrap();
    state.update(&mut screen);
    select(&mut screen, &mut state, &ids[1]);
    let pinned = |state: &State| state.view.as_ref().unwrap().reference.clone().unwrap();
    assert_eq!(pinned(&state).session, ids[0]);
    let session = screen
        .home
        .sessions
        .iter_mut()
        .find(|s| s.id == ids[0])
        .unwrap();
    session.state = SessionState::WaitingForUsage {
        until: Some(sample::NOW + 900),
    };
    state.update(&mut screen);
    assert_eq!(pinned(&state).status, "Waiting for usage");
    assert_eq!(state.selected.as_ref(), Some(&ids[1]));
    assert_eq!(state.revision, original);
    let next = state.frame;
    assert!(
        state
            .handle(&mut screen, Intent::Pin { frame: source })
            .is_err()
    );
    state
        .handle(&mut screen, Intent::Pin { frame: next })
        .unwrap();
    state.update(&mut screen);
    state.handle(&mut screen, Intent::Unpin { source }).unwrap();
    state.update(&mut screen);
    assert_eq!(pinned(&state).session, ids[1]);
    state
        .handle(&mut screen, Intent::Unpin { source: next })
        .unwrap();
    state.update(&mut screen);
    assert!(state.view.as_ref().unwrap().reference.is_none());
}

// [screen.guard] Reselecting a removed session must never restore a copy.
#[test]
fn an_absent_session_or_a_feed_gap_dismisses_the_reference() {
    for gap in [false, true] {
        let (mut screen, mut state) = open();
        let id = ordinary(&screen, &state)[0].clone();
        assert!(
            state
                .handle(&mut screen, Intent::Pin { frame: state.frame })
                .is_err()
        );
        select(&mut screen, &mut state, &id);
        state
            .handle(&mut screen, Intent::Pin { frame: state.frame })
            .unwrap();
        state.update(&mut screen);
        assert!(state.view.as_ref().unwrap().reference.is_some());
        if gap {
            screen.missed_feed();
        } else {
            screen.home.sessions.retain(|s| s.id != id);
        }
        state.update(&mut screen);
        assert!(screen.desktop_pin.is_none());
        assert!(state.view.as_ref().is_none_or(|v| v.reference.is_none()));
    }
}

// [screen.guard] The loop may consume a feed gap, a session disappearing
// or a replacement and the next complete snapshot before drawing one frame.
#[test]
fn a_snapshot_cannot_restore_an_interrupted_copy_between_frames() {
    for disruption in 0..4 {
        let (mut screen, mut state) = open();
        let id = ordinary(&screen, &state)[0].clone();
        select(&mut screen, &mut state, &id);
        state
            .handle(
                &mut screen,
                Intent::Browse {
                    frame: state.frame,
                    page: 2,
                },
            )
            .unwrap();
        state.update(&mut screen);
        assert_eq!(state.page, 2);
        state
            .handle(&mut screen, Intent::Pin { frame: state.frame })
            .unwrap();
        state.update(&mut screen);
        assert!(state.view.as_ref().unwrap().reference.is_some());
        let home = screen.home.clone();
        let snapshot = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
        match disruption {
            0 => screen.missed_feed(),
            1 => screen.daemon(FromDaemon::Restart, screen.ms),
            _ => {
                let mut other = home.clone();
                if disruption == 2 {
                    other.sessions.retain(|s| s.id != id);
                } else {
                    other
                        .sessions
                        .iter_mut()
                        .find(|s| s.id == id)
                        .unwrap()
                        .started += 1;
                }
                screen.daemon(snapshot(other), screen.ms);
            }
        }
        screen.daemon(snapshot(home), screen.ms);
        screen.settle(screen.ms + 1000);
        assert!(screen.home.session(&id).is_some());
        assert!(screen.desktop_pin.is_none());
        state.update(&mut screen);
        assert!(state.view.as_ref().unwrap().reference.is_none());
    }
}

// [queue.person-answers] A user must not be able to freeze a question in a
// separate reader where it can outlive its version.
#[test]
fn pinning_a_session_with_a_question_is_refused() {
    let (mut screen, mut state) = open();
    let id = screen.home.needs[1].session.clone().unwrap();
    select(&mut screen, &mut state, &id);
    assert!(!state.view.as_ref().unwrap().pinnable);
    assert!(
        state
            .handle(&mut screen, Intent::Pin { frame: state.frame })
            .is_err()
    );
    assert!(screen.desktop_pin.is_none());
}
