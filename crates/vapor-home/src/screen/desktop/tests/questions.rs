// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::screen::whole::questions::{editor, queued, withdrawn};
use vapor_proto::home::{Answer, Given, HomeReply, Reply};

// [queue.person-answers] Only the observed version says which rows
// navigate the editor. A label alone cannot disqualify an answer.
#[test]
fn a_menu_control_never_becomes_a_native_answer() {
    let (mut screen, mut state) = destination(true);
    let mut menu = editor();
    let Reply::One { answers } = &mut menu.reply else {
        unreachable!()
    };
    answers.push(Answer {
        id: "pick-2".into(),
        label: "Next option".into(),
        covers: None,
        opens: false,
    });
    menu.seen = vapor_proto::home::menu_version(1, 4, 1);
    for need in [queued(), menu.clone()] {
        screen.home.needs = vec![need];
        state.update(&mut screen);
        assert!(!state.view.as_ref().unwrap().question);
        assert!(
            state
                .review_offer(&screen, state.frame, state.revision, review::Kind::Question)
                .is_err()
        );
        no_writes(&mut screen);
    }
    menu.seen = editor().seen;
    screen.home.needs = vec![menu];
    state.update(&mut screen);
    assert!(state.view.as_ref().unwrap().question);
    no_writes(&mut screen);
}

// [queue.next] [queue.answer-once] Opening a queued form and writing
// an answer are separate from reviewing and submitting it.
#[test]
fn a_revealed_form_can_take_a_native_write_in_after_a_reorder() {
    let (mut screen, mut state) = destination(true);
    let number = present_question(&mut screen, &mut state);
    let mut question = editor();
    let Reply::One { answers } = &mut question.reply else {
        unreachable!()
    };
    answers.push(Answer {
        id: "other".into(),
        label: "Write an answer…".into(),
        covers: None,
        opens: false,
    });
    let mut home = sample::busy();
    home.needs = vec![home.needs.remove(1), question.clone()];
    screen.daemon(
        FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))),
        2_000,
    );
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.requests[1].selected && view.reveal.is_none());
    // The form can arrive first. A pending command blocks review
    // until the client confirms that it opened the editor.
    assert!(!view.question && view.delivery.is_none());
    screen.daemon(FromDaemon::Reply(number, HomeReply::Done), 2_100);
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.question && view.delivery.is_none());
    state
        .review_offer(&screen, state.frame, state.revision, review::Kind::Question)
        .unwrap();
    state.update(&mut screen);
    let key = state
        .view
        .as_ref()
        .unwrap()
        .review
        .as_ref()
        .unwrap()
        .key
        .clone();
    state.choose(&mut screen, state.frame, &key, 1).unwrap();
    state.update(&mut screen);
    replace(&mut screen, &mut state, 0, 0, "Watch");
    home.needs.reverse();
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 2_500);
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.draft.text, "Watch");
    assert!(view.requests[0].selected && view.reveal.is_none());
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    state.preview_answer(&screen, state.frame, &key).unwrap();
    state.update(&mut screen);
    read_all(&mut screen, &mut state, &key);
    no_writes(&mut screen);
    let frame = state.frame;
    state.confirm(&mut screen, frame, &key).unwrap();
    assert!(state.confirm(&mut screen, frame, &key).is_err());
    let sent = screen.asked_so_far;
    assert_ne!(number, sent);
    assert!(
        matches!(&screen.effects()[..], [Effect::Ask(id, HomeRequest::Answer {
        need, seen, given: Given::Text(text)
    })] if *id == sent && *need == question.id && *seen == question.seen && text == "Watch")
    );
    // A second acknowledgment of the shortcut cannot confirm the answer.
    screen.reply(number, HomeReply::Done);
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.delivery.as_ref().unwrap().waiting);
    screen.reply(sent, HomeReply::Done);
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.delivery.as_ref().unwrap().title, "Answer accepted");
    no_writes(&mut screen);
}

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

fn present_question(screen: &mut Screen, state: &mut State) -> u64 {
    state.handle(screen, presented(state)).unwrap();
    screen
        .effects()
        .into_iter()
        .find_map(|e| match e {
            Effect::Ask(
                number,
                HomeRequest::Answer {
                    given: Given::One(id),
                    ..
                },
            ) if id == "reveal" => Some(number),
            _ => None,
        })
        .unwrap()
}

// [queue.first] A delayed reference close or layout update can arrive
// before the active reader reports the selected request.
#[test]
fn window_updates_cannot_cancel_a_question_waiting_to_be_shown() {
    for intent in [
        Intent::Unpin { source: 0 },
        Intent::Resize {
            width: 480,
            zoom: 100,
            compact: true,
        },
        Intent::Visible { active: true },
    ] {
        let (mut screen, mut state) = destination(true);
        let frame = state.frame;
        state.handle(&mut screen, intent).unwrap();
        state.update(&mut screen);
        assert_eq!(state.view.as_ref().unwrap().reveal, Some(0));
        if state.frame != frame {
            assert!(state.handle(&mut screen, receipt(frame, Some(0))).is_err());
        }
        no_writes(&mut screen);
        present_question(&mut screen, &mut state);
        state.update(&mut screen);
        state.handle(&mut screen, presented(&state)).unwrap();
        no_writes(&mut screen);
    }
}

// [queue.first] Dismissing the last answer's notice is independent of
// displaying the next question. A frame that showed the notice is retired.
#[test]
fn dismissing_a_previous_receipt_keeps_the_new_request() {
    let (mut screen, mut state) = destination(true);
    let previous = HomeRequest::Answer {
        need: "previous".into(),
        seen: "old".into(),
        given: Given::Text("First".into()),
    };
    let mut ticket = delivery::Ticket::new(42, &previous).unwrap();
    ticket.observe(42, &mut HomeReply::Done);
    screen.desktop_delivery = Some(ticket);
    state.update(&mut screen);
    let frame = state.frame;
    state
        .handle(&mut screen, Intent::DismissDelivery { frame })
        .unwrap();
    state.update(&mut screen);
    assert!(state.view.as_ref().unwrap().delivery.is_none());
    assert!(state.handle(&mut screen, receipt(frame, Some(0))).is_err());
    no_writes(&mut screen);
    present_question(&mut screen, &mut state);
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

fn post(state: &mut State, screen: &mut Screen, intent: Intent) {
    let receipt = matches!(intent, Intent::Presented { .. });
    state.apply(
        screen,
        Request {
            v: VERSION,
            epoch: state.epoch.clone(),
            id: if receipt { 0 } else { state.last_ack + 1 },
            intent,
        },
    );
}

fn alert(frame: u64) -> Intent {
    let item = queued();
    Intent::Notice {
        frame,
        need: item.id,
        seen: item.seen,
    }
}

// [queue.changed] [queue.first] The host can write both messages before
// the daemon next yields. A covered receipt, even a valid one, must not
// open a question underneath another navigation in the same turn.
#[test]
fn only_the_next_visible_selection_can_open_a_question() {
    for first in [true, false] {
        for kind in 0..6 {
            let (mut screen, mut state) = destination(true);
            let frame = state.frame;
            let old = presented(&state);
            let click = match kind {
                0 => alert(frame),
                1 => alert(frame - 1),
                2 => Intent::Request { frame, index: 0 },
                3 => Intent::Request { frame, index: 1 },
                4 => Intent::Follow { frame, index: 999 },
                _ => Intent::Request { frame, index: 999 },
            };
            let (a, b) = if first { (old, click) } else { (click, old) };
            post(&mut state, &mut screen, a);
            post(&mut state, &mut screen, b);
            state.update(&mut screen);
            assert_eq!(state.error.is_some(), matches!(kind, 1 | 4 | 5));
            assert!(state.frame > frame);
            assert_eq!(
                state.view.as_ref().unwrap().reveal,
                (kind == 2).then_some(0)
            );
            no_writes(&mut screen);
            let current = presented(&state);
            post(&mut state, &mut screen, current);
            state.update(&mut screen);
            if kind == 2 {
                assert_eq!(screen.effects().into_iter().filter(|e| matches!(e,
                    Effect::Ask(_, HomeRequest::Answer { given: Given::One(id), .. }) if id == "reveal"
                )).count(), 1);
            } else {
                no_writes(&mut screen);
            }
        }
    }
}

// [queue.first] A window can cover a question or retire a click before
// Home consumes either. Neither event can rearm the original shortcut.
#[test]
fn a_covered_or_displaced_receipt_never_operates_the_client() {
    for displaced in [false, true] {
        let (mut screen, mut state) = destination(true);
        let frame = state.frame;
        post(&mut state, &mut screen, receipt(frame, Some(0)));
        if displaced {
            post(&mut state, &mut screen, alert(frame));
            post(&mut state, &mut screen, Intent::Visible { active: true });
            post(&mut state, &mut screen, receipt(frame, Some(0)));
        } else {
            post(&mut state, &mut screen, receipt(frame, None));
        }
        state.update(&mut screen);
        no_writes(&mut screen);
        assert_eq!(
            state.view.as_ref().unwrap().reveal,
            (!displaced).then_some(0)
        );
    }
}

// [queue.next] [queue.changed] A preview lasts briefly after the live
// queue loses a question. It stays readable but cannot satisfy a banner.
#[test]
fn an_opening_preview_is_never_proof_of_a_live_occurrence() {
    for before in [true, false] {
        for replacement in [true, false] {
            let (mut screen, mut state) = destination(true);
            present_question(&mut screen, &mut state);
            state.update(&mut screen);
            if before {
                let frame = state.frame;
                post(&mut state, &mut screen, alert(frame));
                state.update(&mut screen);
                assert!(state.opening.is_some());
            }
            let mut gap = sample::busy();
            gap.needs = vec![gap.needs.remove(1)];
            if replacement {
                gap.needs.insert(0, withdrawn());
            }
            screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(gap))), 1_000);
            state.update(&mut screen);
            if !before {
                let frame = state.frame;
                post(&mut state, &mut screen, alert(frame));
                state.update(&mut screen);
            }
            assert!(state.opening.is_none());
            assert_eq!(state.error, Some("missing_request"));
            let view = state.view.as_ref().unwrap();
            assert_eq!(view.controls.page, 3);
            let selected = view.requests.iter().find(|r| r.selected).unwrap();
            assert_eq!(selected.version, crate::queue::version(&queued()));
            assert!(view.reveal.is_none() && !view.question);
            no_writes(&mut screen);
        }
    }
}

// [queue.first] [queue.changed] A banner only selects an exact request.
// Even a pending editor shortcut for the same version must retire.
#[test]
fn an_alert_never_opens_the_client_question() {
    for first in [false, true] {
        let (mut screen, mut state) = destination(first);
        let stale = presented(&state);
        let request = queued();
        let frame = state.frame;
        state.apply(
            &mut screen,
            Request {
                v: VERSION,
                epoch: state.epoch.clone(),
                id: state.last_ack + 1,
                intent: Intent::Notice {
                    frame,
                    need: request.id,
                    seen: request.seen,
                },
            },
        );
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        let index = usize::from(!first);
        assert!(state.error.is_none() && state.frame > frame);
        assert!(view.requests[index].selected && view.review.is_none() && view.reveal.is_none());
        assert!(state.handle(&mut screen, stale).is_err());
        assert!(
            state
                .handle(&mut screen, receipt(state.frame, Some(index)))
                .is_err()
        );
        state.handle(&mut screen, presented(&state)).unwrap();
        assert!(state.opening.is_none());
        no_writes(&mut screen);

        // A subsequent explicit selection still opens exactly this form.
        state
            .handle(
                &mut screen,
                Intent::Request {
                    frame: state.frame,
                    index,
                },
            )
            .unwrap();
        state.update(&mut screen);
        no_writes(&mut screen);
        present_question(&mut screen, &mut state);
    }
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

// [queue.changed] A failed shortcut belongs to one reader. Returning
// to the page does not retry it, but selecting the request can.
#[test]
fn a_refusal_in_the_reader_waits_for_an_explicit_retry() {
    use vapor_proto::home::Refusal;
    let (mut screen, mut state) = destination(true);
    let has = |state: &State, word: &str| {
        state
            .view
            .as_ref()
            .unwrap()
            .reader
            .iter()
            .any(|p| p.text.contains(word))
    };
    let number = present_question(&mut screen, &mut state);
    state.update(&mut screen);
    assert!(has(&state, "Opening question"));
    let frame = state.frame;
    state
        .handle(&mut screen, Intent::Request { frame, index: 0 })
        .unwrap();
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().reveal, None);
    state.handle(&mut screen, presented(&state)).unwrap();
    no_writes(&mut screen);
    screen.daemon(
        FromDaemon::Reply(
            number,
            HomeReply::Refused {
                why: Refusal::Failed,
                say: "No confirmation".into(),
            },
        ),
        1_000,
    );
    state.update(&mut screen);
    assert!(has(&state, "Couldn’t open") && !has(&state, "Show question"));
    assert!(has(&state, "again to retry"));
    screen.home.needs[0].held = Some("Waiting for a connection.".into());
    state.update(&mut screen);
    assert!(!has(&state, "again to retry"));
    screen.home.needs[0].held = None;
    state.update(&mut screen);
    replace(&mut screen, &mut state, 0, 0, "Draft");
    assert!(!has(&state, "again to retry"));
    replace(&mut screen, &mut state, 0, 5, "");
    for page in [0, 3] {
        let frame = state.frame;
        state
            .handle(&mut screen, Intent::Browse { frame, page })
            .unwrap();
        state.update(&mut screen);
        state.handle(&mut screen, presented(&state)).unwrap();
        no_writes(&mut screen);
    }
    let frame = state.frame;
    state
        .handle(&mut screen, Intent::Request { frame, index: 0 })
        .unwrap();
    state.update(&mut screen);
    no_writes(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().reveal, Some(0));
    state.handle(&mut screen, presented(&state)).unwrap();
    assert!(screen.effects().into_iter().any(|e| matches!(e,
        Effect::Ask(_, HomeRequest::Answer { given: Given::One(id), .. }) if id == "reveal"
    )));
    state.update(&mut screen);
    assert!(has(&state, "Opening question") && !has(&state, "Couldn’t open"));
    let mut home = sample::busy();
    home.needs = vec![editor()];
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 2_000);
    state.update(&mut screen);
    assert!(has(&state, "Which target?") && !has(&state, "Opening question"));
    no_writes(&mut screen);
}

// [queue.first] A deliberate desktop selection can replace a highlight
// the person left on a button in the terminal.
#[test]
fn an_old_terminal_highlight_cannot_block_an_explicit_desktop_selection() {
    let (mut screen, mut state) = destination(true);
    screen.move_to(Which::Queue);
    screen.frame();
    screen.input(Input::Key(Key::plain(Code::Right)), 1_200);
    screen.frame();
    no_writes(&mut screen);
    state.update(&mut screen);
    let frame = state.frame;
    state
        .handle(&mut screen, Intent::Request { frame, index: 0 })
        .unwrap();
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().reveal, Some(0));
    state.handle(&mut screen, presented(&state)).unwrap();
    assert!(screen.effects().into_iter().any(|e| matches!(e,
        Effect::Ask(_, HomeRequest::Answer { given: Given::One(id), .. }) if id == "reveal"
    )));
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
        if hide {
            state
                .handle(&mut screen, Intent::Visible { active: true })
                .unwrap();
            state.update(&mut screen);
        }
        assert!(state.view.as_ref().unwrap().reveal.is_none());
        state.handle(&mut screen, presented(&state)).unwrap();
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

// [queue.first] [queue.next] [queue.answer-once] The reader and review
// must refer to the same live question even as another one moves up.
#[test]
fn every_client_keeps_the_selected_question_through_desktop_review() {
    use crate::screen::whole::questions::clients::field;
    use vapor_proto::home::Client;

    for client in Client::ALL {
        let (mut screen, mut state) = open();
        let question = field(client);
        let mut home = sample::busy();
        home.needs = vec![question.clone(), home.needs.remove(1)];
        screen.daemon(
            FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))),
            1_500,
        );
        state.update(&mut screen);
        let frame = state.frame;
        state
            .handle(&mut screen, Intent::Browse { frame, page: 3 })
            .unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.requests[0].selected && view.reveal.is_none() && view.question);
        assert!(view.reader.iter().any(|p| p.text.contains("Which target?")));
        state.handle(&mut screen, presented(&state)).unwrap();
        no_writes(&mut screen);
        home.needs.reverse();
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 2_000);
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(
            view.requests[1].selected && view.reveal.is_none(),
            "{client:?}"
        );
        state
            .review_offer(&screen, state.frame, state.revision, review::Kind::Question)
            .unwrap();
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        let panel = view.review.as_ref().unwrap();
        let key = panel.key.clone();
        assert_eq!(
            view.reader
                .iter()
                .filter(|p| p.text.contains("Phone"))
                .count(),
            1,
            "{client:?}"
        );
        state.choose(&mut screen, state.frame, &key, 1).unwrap();
        state.update(&mut screen);
        read_all(&mut screen, &mut state, &key);
        no_writes(&mut screen);
        state.confirm(&mut screen, state.frame, &key).unwrap();
        let Reply::One { answers } = question.reply else {
            unreachable!()
        };
        assert!(
            matches!(&screen.effects()[..], [Effect::Ask(_, HomeRequest::Answer {
            need, seen, given: Given::One(pick)
        })] if need == &question.id && seen == &question.seen && pick == &answers[1].id)
        );
    }
}
