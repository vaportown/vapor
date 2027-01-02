// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::screen::whole::questions::{editor, queued, withdrawn};
use vapor_proto::home::Given;

fn destination(first: bool) -> (Screen, State) {
    let (mut screen, mut state) = open();
    screen.home.needs = vec![queued(), sample::busy().needs.remove(1)];
    if !first {
        screen.home.needs.reverse();
    }
    state.update(&mut screen);
    let frame = state.frame;
    state
        .handle(&mut screen, Intent::Browse { frame, page: 3 })
        .unwrap();
    state.update(&mut screen);
    no_writes(&mut screen);
    (screen, state)
}

fn receipt(frame: u64, request: Option<usize>) -> Intent {
    Intent::Presented {
        frame,
        rows: vec![],
        reader: None,
        request,
    }
}

fn presented(state: &State) -> Intent {
    receipt(state.frame, state.view.as_ref().unwrap().reveal)
}

// [queue.first] Both a palette covering the reader and an older host
// can report an empty session viewport without showing the request.
#[test]
fn the_reader_must_be_uncovered_before_opening_a_question() {
    let (mut screen, mut state) = destination(true);
    let frame = state.frame;
    let covered = serde_json::from_value(serde_json::json!({
        "op": "presented", "frame": frame, "rows": [], "reader": null
    }))
    .unwrap();
    state.handle(&mut screen, covered).unwrap();
    no_writes(&mut screen);
    state.update(&mut screen);
    assert_eq!(state.frame, frame);
    assert_eq!(state.view.as_ref().unwrap().reveal, Some(0));
    assert!(state.handle(&mut screen, receipt(frame, Some(1))).is_err());
    no_writes(&mut screen);
    state.handle(&mut screen, receipt(frame, Some(0))).unwrap();
    assert!(screen.effects().into_iter().any(|e| matches!(e,
        Effect::Ask(_, HomeRequest::Answer { given: Given::One(id), .. }) if id == "reveal"
    )));
}

// [queue.first] [queue.person-answers] Opening Needs you or selecting
// a row can show its editor. A selection can never confirm an answer.
#[test]
fn the_visible_selected_request_opens_without_an_answer_review() {
    for first in [true, false] {
        let (mut screen, mut state) = destination(first);
        if !first {
            state.handle(&mut screen, presented(&state)).unwrap();
            no_writes(&mut screen);
            let frame = state.frame;
            state
                .handle(&mut screen, Intent::Request { frame, index: 1 })
                .unwrap();
            state.update(&mut screen);
            assert!(state.handle(&mut screen, receipt(frame, None)).is_err());
            no_writes(&mut screen);
        }
        let view = state.view.as_ref().unwrap();
        assert!(!view.question && view.review.is_none());
        state.handle(&mut screen, presented(&state)).unwrap();
        let request = queued();
        assert_eq!(
            screen
                .effects()
                .into_iter()
                .filter_map(|e| match e {
                    Effect::Ask(_, r @ HomeRequest::Answer { .. }) => Some(r),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [HomeRequest::Answer {
                need: request.id,
                seen: request.seen,
                given: Given::One("reveal".into())
            }]
        );
        state.update(&mut screen);
        state.handle(&mut screen, presented(&state)).unwrap();
        let mut next = sample::busy();
        next.needs = vec![next.needs.remove(1), editor()];
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(next))), 2_000);
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.requests[1].selected && view.review.is_none());
        no_writes(&mut screen);
    }
}

// [queue.changed] A stale, covered, or hidden page can't act on the
// request that took a visible item's place.
#[test]
fn a_retired_desktop_frame_cannot_open_a_replacement_question() {
    for hide in [true, false] {
        let (mut screen, mut state) = destination(true);
        let frame = state.frame;
        if hide {
            state
                .handle(&mut screen, Intent::Visible { active: false })
                .unwrap();
        } else {
            screen.home.needs[0].seen.push('2');
            state.update(&mut screen);
        }
        assert!(state.handle(&mut screen, receipt(frame, None)).is_err());
        if !hide {
            state.handle(&mut screen, presented(&state)).unwrap();
        }
        no_writes(&mut screen);
    }
}

// [queue.first] An arrival on an open page requires a selection.
// Native clients report each unchanged viewport only once per frame.
#[test]
fn selecting_the_only_request_gets_a_new_presentation() {
    let (mut screen, mut state) = open();
    screen.home.needs.clear();
    state.update(&mut screen);
    let frame = state.frame;
    state
        .handle(&mut screen, Intent::Browse { frame, page: 3 })
        .unwrap();
    state.update(&mut screen);
    state.handle(&mut screen, presented(&state)).unwrap();
    let mut home = sample::busy();
    home.needs = vec![queued()];
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 1_000);
    state.update(&mut screen);
    let frame = state.frame;
    assert!(state.view.as_ref().unwrap().requests[0].selected);
    assert!(state.view.as_ref().unwrap().layout.reading.picker);
    state.handle(&mut screen, receipt(frame, None)).unwrap();
    no_writes(&mut screen);
    state
        .handle(&mut screen, Intent::Request { frame, index: 0 })
        .unwrap();
    state.update(&mut screen);
    assert!(state.frame > frame);
    assert!(state.handle(&mut screen, receipt(frame, None)).is_err());
    no_writes(&mut screen);
    state.handle(&mut screen, presented(&state)).unwrap();
    assert!(screen.effects().into_iter().any(|e| matches!(e,
        Effect::Ask(_, HomeRequest::Answer { given: Given::One(id), .. }) if id == "reveal"
    )));
}

// [queue.next] Leave the opening request selected through an empty
// update, without blocking a deliberate move to a neighbor.
#[test]
fn the_desktop_list_keeps_the_opening_request_through_a_gap() {
    for (has_peer, notification) in [(true, true), (false, true), (true, false), (false, false)] {
        let (mut screen, mut state) = destination(true);
        state.handle(&mut screen, presented(&state)).unwrap();
        screen.effects();
        let mut gap = sample::busy();
        gap.needs = if has_peer {
            vec![gap.needs.remove(1)]
        } else {
            vec![]
        };
        let peer = gap.needs.first().map(crate::queue::version);
        if notification {
            gap.needs.insert(0, withdrawn());
        }
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(gap))), 1_000);
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.requests.len(), 1 + usize::from(has_peer));
        let selected = view.requests.iter().find(|r| r.selected).unwrap();
        assert_eq!(selected.version, crate::queue::version(&queued()));
        assert!(!view.question && view.review.is_none());
        if has_peer {
            let frame = state.frame;
            state
                .handle(&mut screen, Intent::Request { frame, index: 1 })
                .unwrap();
            state.update(&mut screen);
            let view = state.view.as_ref().unwrap();
            let selected = view.requests.iter().find(|r| r.selected).unwrap();
            assert_eq!(Some(selected.version.clone()), peer);
        }
        no_writes(&mut screen);
    }
}
