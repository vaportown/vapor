// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{HomeReply, Refusal};

fn submit(kind: review::Kind) -> (Screen, State, u64) {
    let (mut screen, mut state, key) = prepared(kind);
    if matches!(kind, review::Kind::Question) {
        state.choose(&mut screen, state.frame, &key, 0).unwrap();
        state.update(&mut screen);
    }
    read_all(&mut screen, &mut state, &key);
    let frame = state.frame;
    state.confirm(&mut screen, frame, &key).unwrap();
    state.update(&mut screen);
    assert!(state.review.is_none());
    assert!(notice(&state).waiting);
    assert!(state.confirm(&mut screen, frame, &key).is_err());
    let number = screen.asked_so_far;
    assert!(screen.asked.contains_key(&number));
    (screen, state, number)
}

fn notice(state: &State) -> &delivery::Notice {
    state.view.as_ref().unwrap().delivery.as_ref().unwrap()
}

// [queue.answer-once] Removing a question or receiving an unrelated
// notification cannot acknowledge the write. A late result may do so once.
#[test]
fn lost_feed_keeps_the_original_ticket_until_home_replies() {
    let (mut screen, mut state, number) = submit(review::Kind::Question);
    screen.effects();
    screen.home.needs.clear();
    screen.reply(number + 1, HomeReply::Done);
    screen.lost_feed();
    state.update(&mut screen);
    let old = state.frame;
    assert!(notice(&state).waiting && notice(&state).problem);
    assert!(
        state
            .handle(&mut screen, Intent::DismissDelivery { frame: old })
            .is_err()
    );
    screen.reply(number, HomeReply::Done);
    state.update(&mut screen);
    assert_eq!(notice(&state).title, "Answer accepted");
    screen.reply(
        number,
        HomeReply::Refused {
            why: Refusal::Changed,
            say: "other".into(),
        },
    );
    state.update(&mut screen);
    assert!(!notice(&state).problem);
    assert!(
        state
            .handle(&mut screen, Intent::DismissDelivery { frame: old })
            .is_err()
    );
    state
        .handle(&mut screen, Intent::DismissDelivery { frame: state.frame })
        .unwrap();
    state.update(&mut screen);
    assert!(state.view.as_ref().unwrap().delivery.is_none());
    no_writes(&mut screen);
}

#[test]
fn only_a_started_session_in_this_list_has_a_reader_link() {
    for (correct, listed) in [(false, false), (true, false), (true, true)] {
        let (mut screen, mut state, number) = submit(review::Kind::Prompt);
        let first = screen.effects();
        let [
            Effect::Started,
            Effect::Ask(_, HomeRequest::Start { key, .. }),
        ] = first.as_slice()
        else {
            panic!()
        };
        let id = if correct { key.clone() } else { "s0".into() };
        screen.reply(number, HomeReply::Started { id: id.clone() });
        if listed {
            let mut home = screen.home.clone();
            home.sessions[0].id.clone_from(&id);
            screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), screen.ms);
        }
        state.update(&mut screen);
        assert!(!notice(&state).waiting);
        assert_eq!(notice(&state).problem, !correct);
        assert_eq!(
            notice(&state).session.as_deref(),
            listed.then_some(id.as_str())
        );
        no_writes(&mut screen);
    }
}

#[test]
fn ambiguous_or_incompatible_replies_never_confirm_an_answer() {
    for (reply, title) in [
        (
            HomeReply::Refused {
                why: Refusal::Changed,
                say: "changed".into(),
            },
            "Question changed or closed",
        ),
        (
            HomeReply::Refused {
                why: Refusal::UsedUp,
                say: "limited".into(),
            },
            "Answer declined",
        ),
        (
            HomeReply::Refused {
                why: Refusal::Failed,
                say: "gone".into(),
            },
            "Answer unconfirmed",
        ),
        (HomeReply::Started { id: "s0".into() }, "Answer unconfirmed"),
    ] {
        let (mut screen, mut state, number) = submit(review::Kind::Question);
        screen.effects();
        screen.reply(number, reply);
        state.update(&mut screen);
        assert!(notice(&state).problem && !notice(&state).waiting);
        assert!(notice(&state).session.is_none());
        assert_eq!(notice(&state).title, title);
        no_writes(&mut screen);
    }
}

// [prompt.names] Unchanged retries re-use the durable launch identity.
// Nothing is queued until another full review and a fresh confirmation.
#[test]
fn restoring_an_unconfirmed_start_does_not_create_a_second_launch() {
    let (mut screen, mut state, number) = submit(review::Kind::Prompt);
    let first = screen.effects();
    let [
        Effect::Started,
        Effect::Ask(
            _,
            HomeRequest::Start {
                key: original,
                prompt,
                ..
            },
        ),
    ] = first.as_slice()
    else {
        panic!()
    };
    screen.reply(
        number,
        HomeReply::Refused {
            why: Refusal::Failed,
            say: "lost".into(),
        },
    );
    for _ in 0..3 {
        state.update(&mut screen);
    }
    assert_eq!(notice(&state).title, "Start unconfirmed");
    let view = state.view.as_ref().unwrap();
    assert_eq!(&view.draft.text, prompt);
    assert!(view.launch && view.draft.editable);
    state
        .handle(
            &mut screen,
            Intent::Review {
                frame: state.frame,
                revision: state.revision,
                kind: review::Kind::Prompt,
            },
        )
        .unwrap();
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.delivery.is_none());
    let key = view.review.as_ref().unwrap().key.clone();
    read_all(&mut screen, &mut state, &key);
    no_writes(&mut screen);
    state.confirm(&mut screen, state.frame, &key).unwrap();
    assert!(matches!(&screen.effects()[..], [
        Effect::Started, Effect::Ask(_, HomeRequest::Start { key, .. })
    ] if key == original));
}
