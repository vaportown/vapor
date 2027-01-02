// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{HomeReply, Place, Refusal};

fn history(draft: &str) -> (Screen, State) {
    let (mut screen, mut state) = open();
    if !draft.is_empty() {
        replace(&mut screen, &mut state, 0, 0, draft);
    }
    let mut closed = screen.home.sessions[0].clone();
    closed.id = "old".into();
    closed.title = "Caraway notes".into();
    closed.summary.clear();
    closed.mission = None;
    closed.state = SessionState::Closed;
    closed.place = Place::Nowhere;
    closed.uses_current_settings = true;
    state
        .handle(
            &mut screen,
            Intent::Search {
                query: "caraway".into(),
            },
        )
        .unwrap();
    state.prepare(&mut screen);
    state.update(&mut screen);
    let query = screen
        .effects()
        .into_iter()
        .find_map(|e| match e {
            Effect::Ask(number, HomeRequest::FindClosed { .. }) => Some(number),
            _ => None,
        })
        .unwrap();
    screen.daemon(
        FromDaemon::Reply(
            query,
            HomeReply::Found {
                sessions: vec![closed],
                chapters: vec![],
            },
        ),
        2000,
    );
    state.update(&mut screen);
    state
        .handle(
            &mut screen,
            Intent::Read {
                frame: state.frame,
                session: Some("old".into()),
            },
        )
        .unwrap();
    state.update(&mut screen);
    assert_eq!(state.selected.as_deref(), Some("old"));
    no_writes(&mut screen);
    (screen, state)
}

fn link(state: &State) -> Option<usize> {
    state
        .view
        .as_ref()?
        .reader_actions()
        .iter()
        .position(|a| matches!(a.to, reader::Target::Reopen(_)))
}

fn review(screen: &mut Screen, state: &mut State) -> String {
    let index = link(state).unwrap();
    state
        .handle(
            screen,
            Intent::Follow {
                frame: state.frame,
                index,
            },
        )
        .unwrap();
    state.update(screen);
    let view = state.view.as_ref().unwrap();
    let panel = view.review.as_ref().unwrap();
    assert_eq!(panel.confirm, "Open in Rex");
    assert!(view.reader.iter().any(|r| r.text == "Caraway notes"));
    assert!(
        view.reader
            .iter()
            .any(|r| r.text.contains("current settings"))
    );
    let key = panel.key.clone();
    assert!(state.confirm(screen, state.frame, &key).is_err());
    read_all(screen, state, &key);
    no_writes(screen);
    key
}

fn submit(screen: &mut Screen, state: &mut State) -> u64 {
    let key = review(screen, state);
    let frame = state.frame;
    state.confirm(screen, frame, &key).unwrap();
    state.update(screen);
    assert!(state.confirm(screen, frame, &key).is_err());
    assert!(link(state).is_none());
    let number = screen.asked_so_far;
    let writes: Vec<_> = screen
        .effects()
        .into_iter()
        .filter(|e| !matches!(e, Effect::Ask(_, HomeRequest::Look { .. })))
        .collect();
    assert!(matches!(writes.as_slice(),
        [Effect::Ask(n, HomeRequest::Open { session, need: None, .. })] if *n == number && session == "old"));
    number
}

// [sessions.reopen] [screen.guard] Opening is not Start. A draft
// returned by the daemon follows the same free-prompt rule as the TUI.
#[test]
fn returning_the_original_request_never_replaces_or_sends_a_prompt() {
    for (initial, expected, title) in [
        ("", "Original", "Request restored"),
        ("Keep writing", "Keep writing", "Prompt unchanged"),
    ] {
        let (mut screen, mut state) = history(initial);
        let number = submit(&mut screen, &mut state);
        screen.reply(
            number,
            HomeReply::Draft {
                prompt: "Original".into(),
                choice: screen.home.choices.default.clone(),
            },
        );
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.draft.text, expected);
        let receipt = view.delivery.as_ref().unwrap();
        assert_eq!(receipt.title, title);
        assert_eq!(receipt.problem, !initial.is_empty());
        no_writes(&mut screen);
    }
}

// [sessions.reopen] [sessions.search] A different incarnation arriving
// before confirmation must not adopt this review or its reading time.
#[test]
fn a_replaced_history_hit_is_no_longer_actionable() {
    let (mut screen, mut state) = history("Stay here");
    let key = review(&mut screen, &mut state);
    let frame = state.frame;
    let mut other = screen.home.sessions[0].clone();
    other.id = "old".into();
    other.started += 1;
    screen.home.sessions.push(other);
    assert!(state.confirm(&mut screen, frame, &key).is_err());
    state.update(&mut screen);
    assert!(state.review.is_none());
    assert_eq!(screen.desktop_draft().text, "Stay here");
    no_writes(&mut screen);
}

// [sessions.reopen] Lost feedback is never an invitation to resend.
#[test]
fn a_lost_reopen_needs_its_own_result_and_dismissal() {
    for reply in [
        HomeReply::Done,
        HomeReply::Refused {
            why: Refusal::Failed,
            say: "offline".into(),
        },
    ] {
        let (mut screen, mut state) = history("Stay here");
        let number = submit(&mut screen, &mut state);
        screen.reply(number + 1, HomeReply::Done);
        state.update(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .delivery
                .as_ref()
                .unwrap()
                .waiting
        );
        let ok = reply == HomeReply::Done;
        screen.reply(number, reply);
        state.update(&mut screen);
        let receipt = state.view.as_ref().unwrap().delivery.as_ref().unwrap();
        assert_eq!(
            receipt.title,
            if ok {
                "Session opened in Rex"
            } else {
                "Reopening unconfirmed"
            }
        );
        assert!(link(&state).is_none());
        state
            .handle(&mut screen, Intent::DismissDelivery { frame: state.frame })
            .unwrap();
        state.update(&mut screen);
        assert!(link(&state).is_some());
        no_writes(&mut screen);
    }
}

// [screen.guard] Hosts with no delivery support can read the result.
#[test]
fn old_or_disconnected_readers_cannot_reopen_history() {
    let (mut screen, mut state) = history("Stay here");
    assert!(link(&state).is_some());
    state.receipts = false;
    state.update(&mut screen);
    assert!(link(&state).is_none());
    state.receipts = true;
    state.update(&mut screen);
    assert!(link(&state).is_some());
    screen.daemon(
        FromDaemon::Offline {
            words: "Local service disconnected".into(),
            stuck: false,
        },
        2020,
    );
    assert!(!screen.connected());
    state.update(&mut screen);
    assert!(link(&state).is_none());
    no_writes(&mut screen);
}
