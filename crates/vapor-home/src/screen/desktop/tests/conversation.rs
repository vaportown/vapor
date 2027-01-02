// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{Client, HomeReply, SessionInput, SessionState};
use vapor_proto::session_approval::Subject;
use vapor_proto::session_input::{self, Availability, Timing};

fn switch(screen: &mut Screen, state: &mut State, replying: bool, anchor: usize, caret: usize) {
    let intent = Intent::Compose {
        frame: state.frame,
        revision: state.revision,
        replying,
        anchor,
        caret,
    };
    state.handle(screen, intent).unwrap();
    state.update(screen).unwrap();
    let draft = &state.view.as_ref().unwrap().draft;
    assert_eq!(draft.reply.as_deref(), replying.then_some("s0"));
}

fn conversation(idle: bool) -> (Screen, State) {
    let (mut screen, mut state) = open();
    screen.effects();
    screen.home.needs.clear();
    let session = screen
        .home
        .sessions
        .iter_mut()
        .find(|s| s.id == "s0")
        .unwrap();
    session.client = Client::Codex;
    session.state = if idle {
        SessionState::Done
    } else {
        SessionState::Working
    };
    session.archive_revision = idle.then_some(7);
    state.update(&mut screen);
    replace(&mut screen, &mut state, 0, 0, "First ☕");
    state
        .handle(
            &mut screen,
            Intent::Read {
                frame: state.frame,
                session: Some("s0".into()),
            },
        )
        .unwrap();
    state.update(&mut screen).unwrap();
    assert!(state.view.as_ref().unwrap().conversation.enter);
    switch(&mut screen, &mut state, true, 6, 9);
    let mut reads = screen.effects().into_iter().filter_map(|e| match e {
        Effect::Ask(
            n,
            HomeRequest::Input {
                action: SessionInput::Read { session },
            },
        ) => Some((n, session)),
        _ => None,
    });
    let (n, id) = reads.next().unwrap();
    assert_eq!(id, "s0");
    assert!(reads.next().is_none());
    let offer = Availability {
        target: session_input::Target {
            subject: Subject {
                host_id: "home".into(),
                task_id: id,
                created_at_secs: 1,
                session_id: "wrapper-s0".into(),
            },
            instance: "1".repeat(32),
            generation: "2".repeat(32),
        },
        prompt_revision: 42,
        idle,
        steer_turn: (!idle).then(|| "3".repeat(32)),
    };
    screen.daemon(
        FromDaemon::Reply(
            n,
            HomeReply::Input {
                offer: Box::new(offer),
            },
        ),
        1100,
    );
    state.update(&mut screen);
    (screen, state)
}

fn pending(timing: Timing) -> (Screen, State, String) {
    let (mut screen, mut state) = conversation(timing == Timing::Reply);
    replace(&mut screen, &mut state, 0, 0, "Now");
    let buttons = &state.view.as_ref().unwrap().conversation;
    assert!(buttons.back && !buttons.enter);
    assert_eq!(buttons.send, timing == Timing::Reply);
    assert_eq!(buttons.queue, timing != Timing::Reply);
    assert_eq!(buttons.steer, timing != Timing::Reply);
    let kind = if timing == Timing::Steer {
        review::Kind::Steer
    } else {
        review::Kind::Reply
    };
    state
        .handle(
            &mut screen,
            Intent::Review {
                frame: state.frame,
                revision: state.revision,
                kind,
            },
        )
        .unwrap();
    state.update(&mut screen).unwrap();
    let panel = state.view.as_ref().unwrap().review.as_ref().unwrap();
    assert_eq!(
        panel.confirm,
        match timing {
            Timing::Reply => "Send reply",
            Timing::Queue => "Queue reply",
            Timing::Steer => "Steer this turn",
        }
    );
    let key = panel.key.clone();
    (screen, state, key)
}

// [sessions.open] [screen.guard]
#[test]
fn every_delivery_time_requires_an_explicit_current_review_and_emits_one_request() {
    for timing in [Timing::Reply, Timing::Queue, Timing::Steer] {
        let (mut screen, mut state, key) = pending(timing);
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        read_all(&mut screen, &mut state, &key);
        state.confirm(&mut screen, state.frame, &key).unwrap();
        state.update(&mut screen).unwrap();
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        let view = state.view.as_ref().unwrap();
        assert!(!view.draft.editable && view.review.is_none());
        assert!(!view.conversation.status.is_empty() && view.conversation.back);
        assert!(!view.conversation.send && !view.conversation.queue && !view.conversation.steer);
        let mut writes = screen
            .effects()
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Ask(
                    _,
                    HomeRequest::Input {
                        action: SessionInput::Send { input },
                    },
                ) => Some(input),
                _ => None,
            });
        let message = writes.next().unwrap();
        assert_eq!(message.timing, timing);
        assert_eq!(message.prompt_revision, 42);
        assert_eq!(
            message.steer_turn,
            (timing == Timing::Steer).then(|| "3".repeat(32))
        );
        assert_eq!(message.text, "Now");
        assert_eq!(message.target.subject.task_id, "s0");
        assert!(writes.next().is_none());
        switch(&mut screen, &mut state, false, 0, 0);
        assert_eq!(state.view.as_ref().unwrap().draft.text, "First ☕");
        no_writes(&mut screen);
    }
}

// [sessions.open] [screen.select]
#[test]
fn changing_fields_preserves_selection_and_keeps_both_histories_separate() {
    let (mut screen, mut state) = conversation(true);
    let revision = state.revision;
    replace(&mut screen, &mut state, 0, 0, "One\ntwo");
    assert!(!state.view.as_ref().unwrap().conversation.send);
    assert!(
        state
            .handle(
                &mut screen,
                Intent::Browse {
                    frame: state.frame,
                    page: 0
                }
            )
            .is_err()
    );
    assert!(
        state
            .handle(
                &mut screen,
                Intent::Review {
                    frame: state.frame,
                    revision: state.revision,
                    kind: review::Kind::Prompt
                }
            )
            .is_err()
    );
    switch(&mut screen, &mut state, false, 7, 4);
    let draft = &state.view.as_ref().unwrap().draft;
    assert_eq!(
        (draft.text.as_str(), draft.anchor, draft.caret),
        ("First ☕", 6, 9)
    );
    assert!(
        state
            .handle(
                &mut screen,
                Intent::Undo {
                    revision,
                    redo: false
                }
            )
            .is_err()
    );
    switch(&mut screen, &mut state, true, 9, 6);
    let draft = &state.view.as_ref().unwrap().draft;
    assert_eq!(
        (draft.text.as_str(), draft.anchor, draft.caret),
        ("One\ntwo", 7, 4)
    );
    state
        .handle(
            &mut screen,
            Intent::Undo {
                revision: state.revision,
                redo: false,
            },
        )
        .unwrap();
    state.update(&mut screen).unwrap();
    assert!(state.view.as_ref().unwrap().draft.text.is_empty());
    switch(&mut screen, &mut state, false, 0, 0);
    assert_eq!(state.view.as_ref().unwrap().draft.text, "First ☕");
}

// [screen.guard] [sessions.open]
#[test]
fn a_steer_cannot_become_an_idle_reply_or_change_the_reviewed_destination() {
    for changed_title in [false, true] {
        let (mut screen, mut state, key) = pending(Timing::Steer);
        read_all(&mut screen, &mut state, &key);
        let session = screen
            .home
            .sessions
            .iter_mut()
            .find(|s| s.id == "s0")
            .unwrap();
        if changed_title {
            session.title.push('!');
        } else {
            session.state = SessionState::Done;
        }
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        state.update(&mut screen);
        let view = state.view.as_ref().unwrap();
        assert!(view.review.is_none());
        assert_eq!(view.draft.text, "Now");
        no_writes(&mut screen);
    }
}

// [sessions.open] [screen.guard]
#[test]
fn a_gap_allows_return_to_the_local_prompt_but_no_new_reply_or_delivery() {
    let (mut screen, mut state) = conversation(true);
    replace(&mut screen, &mut state, 0, 0, "Saved reply");
    let old = state.frame;
    screen.missed_feed();
    state.update(&mut screen).unwrap();
    let view = state.view.as_ref().unwrap();
    assert!(!view.connected);
    assert!(view.conversation.back);
    assert!(!view.conversation.send && !view.conversation.steer && !view.conversation.queue);
    let pick = |frame, revision, replying| Intent::Compose {
        frame,
        revision,
        replying,
        anchor: 0,
        caret: 0,
    };
    assert_eq!(
        state.handle(&mut screen, pick(old, state.revision, false)),
        Err("stale")
    );
    switch(&mut screen, &mut state, false, 0, 0);
    assert_eq!(state.view.as_ref().unwrap().draft.text, "First ☕");
    assert!(
        screen
            .replies
            .protected_sessions()
            .iter()
            .any(|id| id == "s0")
    );
    assert!(
        state
            .handle(&mut screen, pick(state.frame, state.revision, true))
            .is_err()
    );
    no_writes(&mut screen);
}

fn one_input(screen: &mut Screen) -> (u64, SessionInput) {
    let mut input = screen.effects().into_iter().filter_map(|e| match e {
        Effect::Ask(n, HomeRequest::Input { action }) => Some((n, action)),
        _ => None,
    });
    let first = input.next().unwrap();
    assert!(input.next().is_none());
    first
}

fn delivery(screen: &mut Screen, state: &mut State, n: u64, id: &str, phase: session_input::Phase) {
    let receipt = session_input::Receipt {
        request_id: id.to_owned(),
        phase,
    };
    screen.daemon(
        FromDaemon::Reply(n, HomeReply::Delivery { receipt }),
        screen.ms + 1,
    );
    state.update(screen);
}

fn queued() -> (Screen, State, session_input::InputKey) {
    let (mut screen, mut state, key) = pending(Timing::Queue);
    read_all(&mut screen, &mut state, &key);
    state.confirm(&mut screen, state.frame, &key).unwrap();
    state.update(&mut screen);
    let (n, action) = one_input(&mut screen);
    let SessionInput::Send { input } = action else {
        panic!()
    };
    let key = session_input::InputKey {
        request_id: input.request_id,
        subject: input.target.subject,
    };
    assert!(
        !state
            .view
            .as_ref()
            .unwrap()
            .conversation
            .pending
            .as_ref()
            .unwrap()
            .check
    );
    delivery(
        &mut screen,
        &mut state,
        n,
        &key.request_id,
        session_input::Phase::Queued,
    );
    (screen, state, key)
}

fn resolve(screen: &mut Screen, state: &mut State, confirm: &str) -> String {
    let intent = Intent::Review {
        frame: state.frame,
        revision: state.revision,
        kind: review::Kind::Resolve,
    };
    state.handle(screen, intent).unwrap();
    state.update(screen);
    let view = state.view.as_ref().unwrap();
    let panel = view.review.as_ref().unwrap();
    assert!(panel.resolution && !panel.ready);
    assert_eq!(panel.confirm, confirm);
    assert!(view.reader.iter().any(|p| p.text == "Now"));
    let key = panel.key.clone();
    read_all(screen, state, &key);
    key
}

// [sessions.open] [screen.guard] A draft is unlocked only by its receipt.
// Two presses cannot emit two withdrawals or accidentally send a reply.
#[test]
fn a_queued_reply_can_be_checked_and_withdrawn_only_by_its_original_key() {
    use session_input::Phase;
    let (mut screen, mut state, original) = queued();
    let frame = state.frame;
    let view = state.view.as_ref().unwrap();
    let options = view.conversation.pending.as_ref().unwrap();
    assert!(options.check);
    assert_eq!(options.change, Some("withdraw"));
    assert!(
        !String::from_utf8(serde_json::to_vec(view).unwrap())
            .unwrap()
            .contains(&original.request_id)
    );
    state
        .handle(&mut screen, Intent::CheckReply { frame })
        .unwrap();
    assert!(
        state
            .handle(&mut screen, Intent::CheckReply { frame })
            .is_err()
    );
    state.update(&mut screen);
    let (n, action) = one_input(&mut screen);
    assert!(matches!(action, SessionInput::Check { key, cancel: false } if key == original));
    delivery(
        &mut screen,
        &mut state,
        n,
        &original.request_id,
        Phase::Queued,
    );
    let review = resolve(&mut screen, &mut state, "Withdraw reply");
    assert!(state.confirm(&mut screen, frame, &review).is_err());
    let frame = state.frame;
    state.confirm(&mut screen, frame, &review).unwrap();
    assert!(state.confirm(&mut screen, frame, &review).is_err());
    state.update(&mut screen);
    let (n, action) = one_input(&mut screen);
    assert!(matches!(action, SessionInput::Check { key, cancel: true } if key == original));
    delivery(
        &mut screen,
        &mut state,
        n,
        &original.request_id,
        Phase::Cancelled,
    );
    let view = state.view.as_ref().unwrap();
    assert_eq!(view.draft.text, "Now");
    assert!(view.draft.editable && view.conversation.pending.is_none());
    assert!(view.conversation.status.contains("Draft kept"));
    switch(&mut screen, &mut state, false, 0, 0);
    assert_eq!(state.view.as_ref().unwrap().draft.text, "First ☕");
    no_writes(&mut screen);
}

// [sessions.open] [screen.guard] Passive polls can finish during review.
// A claim or a final receipt makes the old withdrawal impossible.
#[test]
fn a_claim_during_the_preview_never_retargets_a_withdrawal_or_retries() {
    use session_input::Phase;
    for phase in [
        Phase::Submitted,
        Phase::OutcomeUnknown,
        Phase::Expired,
        Phase::Refused,
    ] {
        let (mut screen, mut state, original) = queued();
        let key = resolve(&mut screen, &mut state, "Withdraw reply");
        let stale = state.frame;
        screen.ms += 2_001;
        screen.poll_detail();
        state.update(&mut screen);
        let (n, action) = one_input(&mut screen);
        assert!(matches!(action, SessionInput::Check { key, cancel: false } if key == original));
        assert!(!state.view.as_ref().unwrap().review.as_ref().unwrap().ready);
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        delivery(&mut screen, &mut state, n, &original.request_id, phase);
        assert!(state.view.as_ref().unwrap().review.is_none());
        assert!(state.confirm(&mut screen, stale, &key).is_err());
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        let view = state.view.as_ref().unwrap();
        assert_eq!(view.draft.text.is_empty(), phase == Phase::Submitted);
        assert!(
            view.conversation
                .pending
                .as_ref()
                .is_none_or(|r| r.change.is_none())
        );
        no_writes(&mut screen);
    }
}

// [sessions.open] Starting fresh is a local, reviewed discard. An
// unconfirmed reply cannot enter the new editable field as a retry.
#[test]
fn starting_a_new_reply_never_repeats_unconfirmed_text() {
    let (mut screen, mut state, original) = queued();
    for delay in [2_001, 75_001] {
        screen.ms += delay;
        screen.poll_detail();
        let (n, _) = one_input(&mut screen);
        delivery(
            &mut screen,
            &mut state,
            n,
            &original.request_id,
            session_input::Phase::OutcomeUnknown,
        );
    }
    let view = state.view.as_ref().unwrap();
    assert_eq!(
        view.conversation.pending.as_ref().unwrap().change,
        Some("new")
    );
    let key = resolve(&mut screen, &mut state, "Start empty");
    state.handle(&mut screen, Intent::Cancel { key }).unwrap();
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().draft.text, "Now");
    let key = resolve(&mut screen, &mut state, "Start empty");
    state.confirm(&mut screen, state.frame, &key).unwrap();
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.draft.editable && view.draft.text.is_empty());
    assert!(view.conversation.pending.is_none());
    no_writes(&mut screen);
}
