// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::Answer;

pub(in crate::screen) mod clients;

pub(in crate::screen) fn queued() -> Need {
    Need {
        id: "build".into(),
        client: Some(Client::Codex),
        session: Some("s1".into()),
        from: "Build the app".into(),
        text: "1 question".into(),
        reply: Reply::One {
            answers: vec![Answer {
                id: "reveal".into(),
                label: "Show question".into(),
                covers: None,
                opens: false,
            }],
        },
        seen: "question-queued-0123456789abcdef0123456789abcdef-1".into(),
        ..sample::busy().needs.remove(1)
    }
}

fn requests(items: impl IntoIterator<Item = Need>) -> Home {
    let mut home = sample::busy();
    home.needs = items.into_iter().collect();
    home
}

fn actions(screen: &mut Screen) -> Vec<HomeRequest> {
    screen.frame();
    screen
        .effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Ask(_, HomeRequest::Look { .. }) => None,
            Effect::Ask(_, request) => Some(request),
            _ => None,
        })
        .collect()
}

// Deliver the paint that precedes the timer, as the terminal loop does.
fn hold(screen: &mut Screen, since: u64) {
    screen.frame();
    screen.settle(since + HOLD - 1);
    assert!(actions(screen).is_empty());
    screen.settle(since + HOLD);
}

fn reveal(question: &Need) -> HomeRequest {
    HomeRequest::Answer {
        need: question.id.clone(),
        seen: question.seen.clone(),
        given: Given::One("reveal".into()),
    }
}

pub(in crate::screen) fn editor() -> Need {
    Need {
        id: "editor".into(),
        seen: "question-answers-0123456789abcdef0123456789abcdef-2".into(),
        text: "Which target?".into(),
        reply: Reply::One {
            answers: vec![Answer {
                id: "pick-1".into(),
                label: "Tablet".into(),
                covers: None,
                opens: false,
            }],
        },
        ..queued()
    }
}

// [queue.first] [queue.person-answers] The first expanded request needs
// no separate gesture. Seeing it cannot move the prompt cursor.
#[test]
fn the_visible_question_opens_once_without_an_answer() {
    for cols in [40, 60, 80, 120, 220] {
        let question = queued();
        let mut screen = on_a_day(requests([question.clone()]), cols, 30);
        assert!(actions(&mut screen).is_empty());
        screen.settle(HOLD - 1);
        assert!(actions(&mut screen).is_empty());
        screen.settle(HOLD);
        assert_eq!(
            actions(&mut screen),
            [reveal(&question)],
            "{}",
            text(&mut screen)
        );
        assert_eq!(screen.focus, Which::Prompt);
        for ms in [800, 1000, 2000] {
            screen.daemon(all(requests([question.clone()])), ms);
            assert!(actions(&mut screen).is_empty());
        }
    }
}

// [queue.next] [queue.changed] The editor replaces the preview. Only
// sending the person's answer should move the highlight to the neighbor.
#[test]
fn showing_the_question_does_not_advance_to_the_next_item() {
    for cols in [40, 60, 80, 120, 220] {
        let question = queued();
        let other = sample::busy().needs.remove(1);
        let mut screen = on_a_day(requests([question.clone(), other.clone()]), cols, 30);
        screen.frame();
        let show = tap_words(screen.frame(), "Show question").unwrap();
        screen.input(show, 1_000);
        assert_eq!(actions(&mut screen), [reveal(&question)]);
        let shown = text(&mut screen);
        assert!(!shown.contains("Postgres"), "{cols}\n{shown}");
        let editor = editor();
        screen.daemon(all(requests([other, editor.clone()])), 2_000);
        let shown = text(&mut screen);
        assert!(shown.contains("Tablet"), "{cols}\n{shown}");
        let pick = tap_words(screen.frame(), "Tablet").unwrap();
        screen.input(pick, 3_000);
        assert_eq!(
            actions(&mut screen),
            [HomeRequest::Answer {
                need: editor.id,
                seen: editor.seen,
                given: Given::One("pick-1".into()),
            }]
        );
        let shown = text(&mut screen);
        assert!(shown.contains("Postgres"), "{cols}\n{shown}");
    }
}

// [queue.person-answers] Only the wrapper's live queued form can
// authorize opening an editor. Words in an answer are never enough.
#[test]
fn a_label_a_foreign_request_or_an_old_offer_cannot_open_an_editor() {
    for change in [
        |n: &mut Need| n.seen = "question-0123456789abcdef0123456789abcdef-1".into(),
        |n: &mut Need| n.seen = "question-answers-1-2".into(),
        |n: &mut Need| n.kind = NeedKind::Permission,
        |n: &mut Need| n.session = None,
        |n: &mut Need| n.until = Some(sample::NOW),
        |n: &mut Need| n.care = true,
        |n: &mut Need| n.unchecked = true,
        |n: &mut Need| {
            let Reply::One { answers } = &mut n.reply else {
                unreachable!()
            };
            answers[0].id = "pick-1".into();
        },
        |n: &mut Need| {
            let Reply::One { answers } = &mut n.reply else {
                unreachable!()
            };
            answers.push(answers[0].clone());
        },
    ] {
        let mut question = queued();
        change(&mut question);
        let mut screen = on_a_day(requests([question]), 80, 30);
        hold(&mut screen, 0);
        assert!(actions(&mut screen).is_empty(), "{}", text(&mut screen));
    }
}

// [queue.first] [queue.changed] There must be a fresh visible request
// after an interruption, and another still interval for its own version.
#[test]
fn an_unseen_or_interrupted_frame_cannot_open_an_editor() {
    let home = requests([queued()]);
    let mut screen = on_a_day(home.clone(), 80, 30);
    screen.prepare();
    screen.settle(HOLD);
    assert!(actions(&mut screen).is_empty());
    screen.input(Input::Focus(false), 500);
    screen.input(Input::NewColors, 600);
    screen.frame();
    screen.settle(1_000);
    assert!(actions(&mut screen).is_empty());
    screen.input(Input::Focus(true), 1_100);
    screen.daemon(
        FromDaemon::Offline {
            words: "Offline".into(),
            stuck: true,
        },
        1_200,
    );
    screen.frame();
    screen.settle(1_600);
    assert!(actions(&mut screen).is_empty());
    screen.daemon(all(home), 1_700);
    screen.frame();
    let other = Need {
        seen: "question-queued-2-2".into(),
        ..queued()
    };
    screen.daemon(all(requests([other.clone()])), 2_000);
    screen.frame();
    screen.settle(2_100);
    assert!(actions(&mut screen).is_empty());
    screen.settle(2_400);
    assert_eq!(actions(&mut screen), [reveal(&other)]);
}

// [queue.first] [queue.person-answers] The first row can also be a
// different session, or the person can be writing their next prompt.
#[test]
fn a_folded_request_and_a_prompt_draft_never_launch_the_shortcut() {
    let other = sample::busy().needs.remove(1);
    let mut screen = on_a_day(requests([other, queued()]), 80, 30);
    screen.frame();
    screen.settle(HOLD);
    assert!(actions(&mut screen).is_empty());
    screen.input(Input::Paste("build the project".into()), 1_000);
    screen.daemon(all(requests([queued()])), 1_100);
    screen.settle(1_500);
    screen.frame();
    screen.settle(2_000);
    assert!(actions(&mut screen).is_empty());
    assert!(text(&mut screen).contains("build the project"));
}

// [queue.next] The client can report work between the summary and
// the editor. Don't display another session's choices for that frame.
#[test]
fn the_preview_does_not_flash_an_unrelated_question_in_a_gap() {
    let other = sample::busy().needs.remove(1);
    for cols in [40, 60, 80, 120, 220] {
        let mut screen = on_a_day(requests([queued(), other.clone()]), cols, 30);
        hold(&mut screen, 0);
        assert_eq!(actions(&mut screen), [reveal(&queued())]);
        let opening = text(&mut screen);
        assert!(opening.contains("Opening question"), "{cols}\n{opening}");
        assert!(!opening.contains("Show question"), "{cols}\n{opening}");
        screen.daemon(all(requests([other.clone()])), 1_000);
        let waiting = text(&mut screen);
        assert!(waiting.contains("Opening question"), "{cols}\n{waiting}");
        assert!(waiting.contains("Build the app"), "{cols}\n{waiting}");
        assert!(waiting.contains("NEEDS YOU · 2"), "{cols}\n{waiting}");
        assert!(!waiting.contains("Postgres"), "{cols}\n{waiting}");
        screen.daemon(all(requests([other.clone(), editor()])), 1_500);
        assert!(text(&mut screen).contains("Tablet"));
        screen.input(Input::Key(Key::plain(Code::Down)), 2_000);
        let entered = text(&mut screen);
        assert!(entered.contains("Tablet"), "{cols}\n{entered}");
        assert!(actions(&mut screen).is_empty());
    }
}

// [queue.person-answers] The offer and the first choice can occupy
// the same cells. A tap arriving across a repaint cannot take it.
#[test]
fn a_tap_on_the_preview_cannot_choose_the_answer_that_replaced_it() {
    let mut screen = on_a_day(requests([queued()]), 80, 30);
    let show = tap_words(screen.frame(), "Show question").unwrap();
    hold(&mut screen, 0);
    assert_eq!(actions(&mut screen), [reveal(&queued())]);
    let mut offer = editor();
    offer.text = queued().text;
    screen.daemon(all(requests([offer])), HOLD + 20);
    let choice = tap_words(screen.frame(), "Tablet").unwrap();
    assert_eq!(show, choice);
    screen.input(show, HOLD + 21);
    assert!(actions(&mut screen).is_empty());
    screen.input(choice, HOLD * 3);
    assert_eq!(actions(&mut screen).len(), 1);
}

// [queue.next] A second queued question in a continuing session
// can share its notification with the first one.
#[test]
fn another_question_after_an_editor_can_keep_the_same_notification() {
    let (mut screen, _) = opened_preview();
    let mut first = editor();
    first.id = queued().id;
    screen.daemon(all(requests([first])), 1_000);
    let pick = tap_words(screen.frame(), "Tablet").unwrap();
    screen.input(pick, 1_600);
    assert_eq!(actions(&mut screen).len(), 1);
    let mut second = queued();
    second.seen = vapor_proto::home::queued_version(3, 3);
    screen.daemon(all(requests([second.clone()])), 2_000);
    hold(&mut screen, 2_000);
    assert_eq!(actions(&mut screen), [reveal(&second)]);
}

fn opened_preview() -> (Screen, u64) {
    let mut screen = on_a_day(requests([queued(), sample::busy().needs.remove(1)]), 80, 32);
    hold(&mut screen, 0);
    screen.frame();
    let sent = screen.effects().into_iter().find_map(|e| match e {
        Effect::Ask(number, request) if request == reveal(&queued()) => Some(number),
        _ => None,
    });
    (screen, sent.expect("visible editor"))
}

// [queue.changed] The notification can survive withdrawal of its form.
// Its temporary route to the session takes the same place in the list.
pub(in crate::screen) fn withdrawn() -> Need {
    Need {
        kind: NeedKind::CheckSession,
        reply: Reply::Pane,
        seen: "12345".into(),
        text: "Open the session to continue".into(),
        ..queued()
    }
}

// [queue.changed] An answer draft in the same session also has a
// question-pane version, but only the Codex editor can replace the preview.
#[test]
fn a_decision_with_a_pane_draft_cannot_take_a_codex_editors_place() {
    let mut decision = sample::busy().needs.remove(1);
    decision.session = queued().session;
    decision.client = Some(Client::Codex);
    decision.decision = Some(vapor_proto::home::Decision {
        comparison: false,
        requested: false,
        original: Some(decision.seen.clone()),
    });
    decision.seen = vapor_proto::below::pane_version(9, &decision);
    let Reply::One { answers } = &mut decision.reply else {
        unreachable!()
    };
    let write = answers.last_mut().unwrap();
    write.id = vapor_proto::home::EDIT_DRAFT.into();
    write.label = "Edit draft…".into();
    for gap in [true, false] {
        let (mut screen, _) = opened_preview();
        if gap {
            screen.daemon(all(requests([withdrawn(), decision.clone()])), 800);
            let shown = text(&mut screen);
            assert!(shown.contains("Opening question"), "{shown}");
        }
        screen.daemon(all(requests([editor(), decision.clone()])), 2_000);
        let shown = text(&mut screen);
        assert!(shown.contains("Tablet"), "{gap} {shown}");
        assert!(actions(&mut screen).is_empty());
        let pick = tap_words(screen.frame(), "Tablet").unwrap();
        screen.input(pick, 3_000);
        assert_eq!(
            actions(&mut screen),
            [HomeRequest::Answer {
                need: editor().id,
                seen: editor().seen,
                given: Given::One("pick-1".into()),
            }]
        );
    }
}

#[test]
fn a_withdrawn_form_and_its_notification_have_one_place() {
    for leave in [false, true] {
        let (mut screen, _) = opened_preview();
        let other = sample::busy().needs.remove(1);
        screen.daemon(all(requests([withdrawn(), other.clone()])), 800);
        let shown = text(&mut screen);
        assert!(
            shown.contains("NEEDS YOU · 2") && shown.contains("Opening question"),
            "{shown}"
        );
        if leave {
            screen.input(Input::Key(Key::plain(Code::Down)), 1_000);
            screen.frame();
            screen.input(Input::Key(Key::plain(Code::Down)), 1_500);
            assert!(text(&mut screen).contains("Postgres"));
        }
        screen.daemon(all(requests([other, editor()])), 2_000);
        let shown = text(&mut screen);
        assert_eq!(shown.contains("Postgres"), leave, "{shown}");
        assert_eq!(shown.contains("Tablet"), !leave, "{shown}");
        assert!(actions(&mut screen).is_empty());
    }
}

// [queue.next] Moving past a temporary row restores its normal place.
// Once the person answers the neighbor, continue from the neighbor.
#[test]
fn an_answer_after_skipping_the_preview_advances_from_the_chosen_row() {
    let (mut screen, _) = opened_preview();
    let other = sample::busy().needs.remove(1);
    let third = Need {
        session: Some("s3".into()),
        ..editor()
    };
    screen.daemon(all(requests([withdrawn(), other.clone(), third])), 800);
    screen.frame();
    screen.input(Input::Key(Key::plain(Code::Down)), 1_000);
    screen.frame();
    screen.input(Input::Key(Key::plain(Code::Down)), 1_500);
    let shown = text(&mut screen);
    assert!(shown.contains("Postgres"), "{shown}");
    let pick = tap_words(screen.frame(), "Postgres").unwrap();
    screen.input(pick, 2_000);
    assert_eq!(
        actions(&mut screen),
        [HomeRequest::Answer {
            need: other.id,
            seen: other.seen,
            given: Given::One("1".into()),
        }]
    );
    let shown = text(&mut screen);
    assert!(shown.contains("Tablet"), "{shown}");
}

// [queue.next] A tap in the space below the preview must not start
// writing in the next request's field.
#[test]
fn the_question_being_opened_has_no_input_from_a_neighbor() {
    let (mut screen, _) = opened_preview();
    let other = sample::busy().needs.remove(2);
    assert_eq!(other.reply, Reply::Text);
    screen.daemon(all(requests([other])), 800);
    assert!(text(&mut screen).contains("Opening question"));
    let cx = screen.cx(Which::Queue);
    let queue = &mut screen.parts[Which::Queue as usize];
    assert!(!queue.has_input(&screen.home, &cx));
    assert!(!queue.focus_input(&screen.home, &cx));
    assert!(actions(&mut screen).is_empty());
}

// [queue.person-answers] [queue.changed] Waiting can end in a timeout.
// Enter meant for the missing editor cannot answer the next question.
#[test]
fn a_lost_editor_cannot_leave_an_answer_selected_on_its_neighbor() {
    for (gap, refused) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut screen, number) = opened_preview();
        let other = sample::busy().needs.remove(1);
        if gap {
            screen.daemon(all(requests([other.clone()])), 800);
        }
        screen.frame();
        screen.input(Input::Key(Key::plain(Code::Down)), 1_000);
        assert_eq!(screen.focus, Which::Queue);
        screen.input(Input::Key(Key::plain(Code::Enter)), 1_500);
        assert!(actions(&mut screen).is_empty());
        if refused {
            screen.daemon(
                FromDaemon::Reply(
                    number,
                    HomeReply::Refused {
                        why: Refusal::Failed,
                        say: "No confirmation".into(),
                    },
                ),
                2_000,
            );
        } else {
            screen.clock(sample::NOW + 12, 0);
        }
        screen.daemon(all(requests([other])), 12_000);
        let shown = text(&mut screen);
        assert!(shown.contains("Postgres"), "{shown}");
        screen.input(Input::Key(Key::plain(Code::Enter)), 13_000);
        assert!(
            actions(&mut screen).is_empty(),
            "gap={gap} refused={refused}\n{shown}"
        );
    }
}

// [queue.changed] A question forwarded from a different client is
// never the editor advertised by the queued Codex request.
#[test]
fn a_different_client_in_the_same_session_cannot_replace_the_preview() {
    for client in Client::ALL.into_iter().filter(|c| *c != Client::Codex) {
        let mut foreign = queued();
        foreign.client = Some(client);
        let mut screen = on_a_day(requests([foreign]), 80, 30);
        hold(&mut screen, 0);
        assert!(actions(&mut screen).is_empty(), "{client:?}");

        let (mut screen, _) = opened_preview();
        screen.daemon(all(requests([clients::field(client)])), 800);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Opening question") && !shown.contains("Tablet"),
            "{client:?}\n{shown}"
        );
        assert!(actions(&mut screen).is_empty());
    }
}

// [queue.unsure] Codex can return a partial question with no controls.
// Show its route to the session instead of a second copy of the preview.
#[test]
fn a_read_only_replacement_keeps_one_row_and_a_way_to_open_the_session() {
    let (mut screen, _) = opened_preview();
    let partial = Need {
        id: queued().id,
        kind: NeedKind::CheckSession,
        reply: Reply::Pane,
        text: "Read the full question in Codex".into(),
        ..editor()
    };
    screen.daemon(
        all(requests([sample::busy().needs.remove(1), partial])),
        1_000,
    );
    let shown = text(&mut screen);
    assert!(shown.contains("Read the full question in Codex"), "{shown}");
    assert!(
        shown.contains("NEEDS YOU · 2") && !shown.contains("Opening question"),
        "{shown}"
    );
    assert!(tap_words(screen.frame(), "Open").is_some());
    assert!(actions(&mut screen).is_empty());
}

// [queue.answer-once] [queue.changed] The same preview can disappear
// and return while the daemon reconnects. Leave any retry to the person.
#[test]
fn a_lost_reply_never_triggers_a_second_shortcut() {
    let (mut screen, first) = opened_preview();
    screen.daemon(all(requests([])), 800);
    screen.frame();
    screen.missed_feed();
    screen.frame();
    screen.clock(sample::NOW + 12, 0);
    screen.daemon(all(requests([queued()])), 12_000);
    screen.frame();
    for ms in [12_300, 12_400, 12_800, 13_000] {
        screen.settle(ms);
        assert!(actions(&mut screen).is_empty(), "{}", text(&mut screen));
    }
    let retry = tap_words(screen.frame(), "Show question").unwrap();
    screen.input(retry, 14_000);
    assert_eq!(actions(&mut screen), [reveal(&queued())]);
    screen.daemon(
        FromDaemon::Reply(
            first,
            HomeReply::Refused {
                why: Refusal::Changed,
                say: "Stale reply".into(),
            },
        ),
        15_000,
    );
    let shown = text(&mut screen);
    assert!(shown.contains("Opening question"), "{shown}");
    assert!(!shown.contains("Stale reply"));
}

fn refused_preview() -> Screen {
    let (mut screen, number) = opened_preview();
    screen.daemon(
        FromDaemon::Reply(
            number,
            HomeReply::Refused {
                why: Refusal::Failed,
                say: "The client didn't confirm your answer.".into(),
            },
        ),
        1_000,
    );
    screen
}

// [queue.person-answers] A refusal leaves both the fallback and the
// session available. A real answer will always need a separate gesture.
#[test]
fn a_refused_shortcut_keeps_the_same_request_and_a_manual_fallback() {
    let mut screen = refused_preview();
    for ms in [1_100, 1_500, 2_000] {
        screen.settle(ms);
        assert!(actions(&mut screen).is_empty());
    }
    let shown = text(&mut screen);
    assert!(
        shown.contains("Show question") && shown.contains("Open"),
        "{shown}"
    );
    assert!(!shown.contains("your answer"), "{shown}");
    assert!(!shown.contains("Postgres"), "{shown}");
    assert!(shown.contains("Couldn’t open"), "{shown}");
    let retry = tap_words(screen.frame(), "Show question").unwrap();
    screen.input(retry, 2_100);
    assert_eq!(actions(&mut screen), [reveal(&queued())]);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Opening question") && !shown.contains("Couldn’t open"),
        "{shown}"
    );
}

// [queue.changed] If the client times out and recovers, a retry
// belongs only to the preview that offered the shortcut.
#[test]
fn a_late_editor_and_a_session_fallback_retire_the_refusal() {
    let suspended = Need {
        kind: NeedKind::CheckSession,
        reply: Reply::Pane,
        text: "Open the session to read the question.".into(),
        ..queued()
    };
    for fallback in [None, Some(suspended), Some(withdrawn())] {
        let mut screen = refused_preview();
        let other = sample::busy().needs.remove(1);
        if let Some(pane) = fallback {
            screen.daemon(all(requests([pane, other.clone()])), 1_500);
            let shown = text(&mut screen);
            assert!(
                shown.contains("Open the session")
                    && !shown.contains("Show question")
                    && !shown.contains("Couldn’t open"),
                "{shown}"
            );
        }
        // The editor may take a new ID behind the other request.
        screen.daemon(all(requests([other, editor()])), 2_000);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Tablet")
                && !shown.contains("Show question")
                && !shown.contains("Couldn’t open"),
            "{shown}"
        );
        assert!(actions(&mut screen).is_empty());
    }
}

// [queue.next] Timing out restores manual actions. A late form
// replaces a highlighted preview even when the list reorders.
#[test]
fn the_timer_cannot_move_a_late_question_to_the_back() {
    let (mut screen, _) = opened_preview();
    let other = sample::busy().needs.remove(1);
    screen.clock(sample::NOW + 12, 0);
    screen.daemon(all(requests([queued(), other.clone()])), 12_000);
    assert!(text(&mut screen).contains("Show question"));
    screen.daemon(all(requests([withdrawn(), other.clone()])), 12_500);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Open the session") && !shown.contains("Opening question"),
        "{shown}"
    );
    screen.daemon(all(requests([other, editor()])), 13_000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Tablet") && !shown.contains("Postgres"),
        "{shown}"
    );
    assert!(actions(&mut screen).is_empty());
}

// [queue.next] An explicit move to another request wins, even if
// the client finishes opening the first editor a moment later.
#[test]
fn a_late_editor_cannot_pull_the_highlight_back() {
    for refused in [false, true] {
        let other = sample::busy().needs.remove(1);
        let mut screen = if refused {
            let mut screen = refused_preview();
            screen.daemon(all(requests([withdrawn(), other.clone()])), 1_500);
            screen
        } else {
            let (mut screen, _) = opened_preview();
            screen.daemon(all(requests([other.clone()])), 1_000);
            screen
        };
        let peer = tap_words(screen.frame(), "Add rate").unwrap();
        screen.input(peer, 2_000);
        assert!(text(&mut screen).contains("Postgres"));
        screen.daemon(all(requests([editor(), other])), 3_000);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Postgres")
                && !shown.contains("Tablet")
                && !shown.contains("Couldn’t open"),
            "{shown}"
        );
        assert!(actions(&mut screen).is_empty());
    }
}

// [queue.changed] Navigation receipts can cross after a timeout.
// A refusal for Previous must not cancel a newer Next on this menu.
#[test]
fn only_the_latest_control_can_finish_opening_the_same_menu() {
    let mut menu = editor();
    menu.seen = vapor_proto::home::menu_version(1, 3, 1);
    let Reply::One { answers } = &mut menu.reply else {
        unreachable!()
    };
    for label in ["Previous option", "Next option"] {
        answers.push(Answer {
            id: format!("pick-{}", answers.len() + 1),
            label: label.into(),
            covers: None,
            opens: false,
        });
    }
    let mut screen = on_a_day(requests([menu]), 80, 32);
    let mut tap = |label: &str, id: &str, ms| {
        screen.clock(sample::NOW + ms / 1_000, 0);
        let button = tap_words(screen.frame(), label).unwrap();
        screen.input(button, ms);
        screen
            .effects()
            .into_iter()
            .find_map(|e| match e {
                Effect::Ask(
                    number,
                    HomeRequest::Answer {
                        given: Given::One(control),
                        ..
                    },
                ) if control == id => Some(number),
                _ => None,
            })
            .unwrap()
    };
    let first = tap("Previous option", "pick-2", 1_000);
    let second = tap("Next option", "pick-3", 13_000);
    let refused = || HomeReply::Refused {
        why: Refusal::Failed,
        say: "No confirmation".into(),
    };
    screen.daemon(FromDaemon::Reply(first, refused()), 14_000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Opening question") && !shown.contains("Next option"),
        "{shown}"
    );
    screen.daemon(FromDaemon::Reply(second, refused()), 15_000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("didn’t update") && shown.contains("Next option"),
        "{shown}"
    );
    assert!(actions(&mut screen).is_empty());
}

// [queue.next] The missing item still has a place between its neighbors.
#[test]
fn arrows_can_leave_an_opening_question_in_either_direction() {
    for (direction, answer) in [(Code::Up, "Postgres"), (Code::Down, "Tablet")] {
        let before = sample::busy().needs.remove(1);
        let after = Need {
            session: Some("s3".into()),
            ..editor()
        };
        let mut screen = on_a_day(requests([before.clone(), queued(), after.clone()]), 80, 32);
        let select = tap_words(screen.frame(), "Build the app").unwrap();
        screen.input(select, 1_000);
        hold(&mut screen, 1_000);
        assert_eq!(
            actions(&mut screen),
            [reveal(&queued())],
            "{}",
            text(&mut screen)
        );
        screen.daemon(all(requests([before, after])), 1_500);
        screen.frame();
        screen.input(Input::Key(Key::plain(direction)), 2_000);
        let shown = text(&mut screen);
        assert_eq!(screen.focus, Which::Queue, "{direction:?}\n{shown}");
        assert!(shown.contains(answer), "{direction:?}\n{shown}");
        assert!(actions(&mut screen).is_empty());
    }
}

// [queue.first] Opening one queued form must never open the other
// one in the background. A tap on its own row makes it eligible.
#[test]
fn switching_between_queued_questions_opens_only_the_new_selection() {
    let second = Need {
        session: Some("s2".into()),
        id: "second".into(),
        seen: vapor_proto::home::queued_version(2, 1),
        from: "Second job".into(),
        ..queued()
    };
    let mut screen = on_a_day(requests([queued(), second.clone()]), 80, 32);
    hold(&mut screen, 0);
    assert_eq!(actions(&mut screen), [reveal(&queued())]);
    let peer = tap_words(screen.frame(), "Second job").unwrap();
    screen.input(peer, 1_000);
    screen.frame();
    screen.settle(1_000 + HOLD - 1);
    assert!(actions(&mut screen).is_empty());
    screen.settle(1_000 + HOLD);
    assert_eq!(actions(&mut screen), [reveal(&second)]);
    screen.daemon(all(requests([editor(), second])), 2_000);
    let shown = text(&mut screen);
    assert!(!shown.contains("Tablet"), "{shown}");
}

// [queue.first] [queue.show-all] The first occurrence of an option
// should be its button. Keep supporting text that is absent from it.
#[test]
fn a_complete_codex_menu_shows_each_answer_once() {
    let mut offer = editor();
    offer.text = "Question 1/1 (1 unanswered)\nWhich target?\n\n› 1. Tablet\n2. Phone\n\ntab to add notes | enter to submit answer | esc to interrupt".into();
    let Reply::One { answers } = &mut offer.reply else {
        unreachable!()
    };
    answers.push(Answer {
        id: "pick-2".into(),
        label: "Phone".into(),
        covers: None,
        opens: false,
    });
    for cols in [40, 60, 80, 120, 220] {
        let mut screen = on_a_day(requests([offer.clone()]), cols, 32);
        let shown = text(&mut screen);
        assert!(shown.contains("Which target?"), "{shown}");
        assert!(!shown.contains("2. Phone"), "{cols}\n{shown}");
        assert!(!shown.contains("enter to submit"), "{shown}");
        let phone = tap_words(screen.frame(), "Phone").unwrap();
        screen.input(phone, 1_000);
        assert_eq!(
            actions(&mut screen),
            [HomeRequest::Answer {
                need: offer.id.clone(),
                seen: offer.seen.clone(),
                given: Given::One("pick-2".into())
            }],
            "{cols}\n{shown}"
        );
    }
    offer.text = offer
        .text
        .replace("Tablet\n", "Tablet\nIncludes the keyboard\n");
    let mut screen = on_a_day(requests([offer]), 80, 32);
    let shown = text(&mut screen);
    assert!(shown.contains("Includes the keyboard"), "{shown}");
}

// [queue.next] [queue.person-answers] On a clipped menu the first
// button can be an answer and the next a control with the same wording
// as an answer on a different menu. Never trigger either automatically.
#[test]
fn a_manual_editor_action_keeps_its_place_but_an_answer_advances() {
    for answers in [0, 1, 2] {
        let mut menu = editor();
        menu.seen = format!("question-menu-{answers}-00000000000000000000000000000001-3");
        let Reply::One { answers: labels } = &mut menu.reply else {
            unreachable!()
        };
        if answers == 0 {
            labels.clear();
        }
        let pick = format!("pick-{}", labels.len() + 1);
        labels.push(Answer {
            id: pick.clone(),
            label: "Expand question".into(),
            covers: None,
            opens: false,
        });
        let other = sample::busy().needs.remove(1);
        let mut screen = on_a_day(requests([menu.clone(), other.clone()]), 80, 32);
        hold(&mut screen, 0);
        assert!(actions(&mut screen).is_empty());
        let tap = tap_words(screen.frame(), "Expand question").unwrap();
        screen.input(tap, 1_000);
        assert_eq!(
            actions(&mut screen),
            [HomeRequest::Answer {
                need: menu.id,
                seen: menu.seen,
                given: Given::One(pick),
            }]
        );
        let shown = text(&mut screen);
        assert_eq!(shown.contains("Postgres"), answers == 2, "{shown}");
        if answers < 2 {
            screen.daemon(all(requests([other, editor()])), 1_300);
            screen.settle(2_000);
            let shown = text(&mut screen);
            assert!(
                shown.contains("Tablet") && !shown.contains("Postgres"),
                "{shown}"
            );
        }
    }
}
