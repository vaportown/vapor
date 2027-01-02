// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{Answer, Given, NeedKind, Reply};

const PROMPT: &str = "Keep my new task";
const WORDS: &str = "Résumé 👩🏽‍💻\nこちらへ";

fn start(reply: Reply) -> (Screen, State, String) {
    let (mut screen, mut state) = open();
    replace(&mut screen, &mut state, 0, 0, PROMPT);
    let mut item = screen.home.needs[1].clone();
    item.reply = reply;
    item.text = "Where should we start?".into();
    screen.home.needs = vec![item];
    screen.effects();
    state.update(&mut screen);
    let key = begin(&mut screen, &mut state);
    (screen, state, key)
}

fn begin(screen: &mut Screen, state: &mut State) -> String {
    state
        .review_offer(screen, state.frame, state.revision, review::Kind::Question)
        .unwrap();
    state.update(screen);
    state
        .view
        .as_ref()
        .unwrap()
        .review
        .as_ref()
        .unwrap()
        .key
        .clone()
}

fn options(other: bool) -> Vec<Answer> {
    let mut items: Vec<_> = ["First", "Second", "Third"]
        .into_iter()
        .enumerate()
        .map(|(i, label)| Answer {
            id: i.to_string(),
            label: label.into(),
            covers: None,
            opens: false,
        })
        .collect();
    if other {
        items.push(Answer {
            id: "other".into(),
            label: "Other…".into(),
            covers: None,
            opens: false,
        });
    }
    items
}

fn submitted(screen: &mut Screen, state: &mut State, key: &str, expected: Given) {
    let need = screen.home.needs[0].clone();
    let frame = state.frame;
    state.confirm(screen, frame, key).unwrap();
    assert!(state.confirm(screen, frame, key).is_err());
    let effects = screen.effects();
    assert!(
        matches!(&effects[..], [Effect::Ask(_, HomeRequest::Answer {need: id, seen, given})]
        if *id == need.id && *seen == need.seen && given == &expected)
    );
    assert_eq!(screen.desktop_draft().text, PROMPT);
}

// [queue.person-answers] [screen.select] [queue.answer-once]
#[test]
fn written_answer_has_its_own_history_and_a_read_only_preview() {
    let (mut screen, mut state, key) = start(Reply::Text);
    let draft = &state.view.as_ref().unwrap().draft;
    assert_eq!(draft.answer.as_deref(), Some(key.as_str()));
    assert!(draft.text.is_empty());
    assert!(state.preview_answer(&screen, state.frame, &key).is_err());
    replace(&mut screen, &mut state, 0, 0, WORDS);
    assert_eq!(screen.desktop_draft().text, PROMPT);
    let old_revision = state.revision;
    assert!(
        state
            .handle(
                &mut screen,
                Intent::Replace {
                    revision: old_revision,
                    anchor: 10,
                    caret: 10,
                    insert: "x".into(),
                    typing: true,
                }
            )
            .is_err()
    );
    for redo in [false, true] {
        state
            .handle(
                &mut screen,
                Intent::Undo {
                    revision: state.revision,
                    redo,
                },
            )
            .unwrap();
        state.update(&mut screen);
        assert_eq!(
            state.view.as_ref().unwrap().draft.text,
            if redo { WORDS } else { "" }
        );
    }
    read_all(&mut screen, &mut state, &key);
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    let revision = state.revision;
    state.preview_answer(&screen, state.frame, &key).unwrap();
    state.update(&mut screen);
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
    let view = state.view.as_ref().unwrap();
    assert!(view.reader.iter().any(|line| line.text == WORDS));
    assert!(view.review.as_ref().unwrap().written);
    assert!(!view.review.as_ref().unwrap().ready);
    no_writes(&mut screen);
    read_all(&mut screen, &mut state, &key);
    submitted(&mut screen, &mut state, &key, Given::Text(WORDS.into()));
}

// [queue.changed] [screen.guard] [queue.answer-once]
#[test]
fn multiple_choices_toggle_and_are_submitted_in_display_order() {
    let (mut screen, mut state, key) = start(Reply::Several {
        answers: options(false),
    });
    assert!(state.choose(&mut screen, state.frame, &key, 3).is_err());
    assert!(
        state
            .choose(&mut screen, state.frame, &key, usize::MAX)
            .is_err()
    );
    for (at, expected) in [
        (2, vec![2]),
        (1, vec![1, 2]),
        (0, vec![0, 1, 2]),
        (1, vec![0, 2]),
    ] {
        let frame = state.frame;
        state.choose(&mut screen, frame, &key, at).unwrap();
        state.update(&mut screen);
        assert!(state.choose(&mut screen, frame, &key, at).is_err());
        let panel = state.view.as_ref().unwrap().review.as_ref().unwrap();
        assert!(panel.multiple && !panel.ready && panel.picked.is_none());
        assert_eq!(panel.selected, expected);
        let view = state.view.as_ref().unwrap();
        assert!(view.links.is_empty());
        assert_eq!(panel.choices.len(), 3);
        for (i, action) in panel.choices.iter().enumerate() {
            let verb = if expected.contains(&i) {
                "Remove"
            } else {
                "Select"
            };
            assert_eq!(action.choice, i);
            assert_eq!(action.label, format!("{verb} {}", i + 1));
            assert!(
                view.reader[action.paragraph]
                    .text
                    .ends_with(&panel.options[i])
            );
        }
        read_all(&mut screen, &mut state, &key);
        no_writes(&mut screen);
    }
    submitted(
        &mut screen,
        &mut state,
        &key,
        Given::Several(vec!["0".into(), "2".into()]),
    );
}

// [queue.changed] [queue.person-answers]
#[test]
fn other_opens_the_editor_and_the_review_names_every_chosen_option() {
    for multiple in [false, true] {
        let answers = options(true);
        let (mut screen, mut state, key) = start(if multiple {
            Reply::Several { answers }
        } else {
            Reply::One { answers }
        });
        state.choose(&mut screen, state.frame, &key, 1).unwrap();
        state.update(&mut screen);
        let choices = &state
            .view
            .as_ref()
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .choices;
        assert_eq!(choices.iter().any(|c| c.choice == 1), multiple);
        let other = choices.last().unwrap();
        assert_eq!(other.label, "Write…");
        state
            .choose(&mut screen, state.frame, &key, other.choice)
            .unwrap();
        state.update(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .review
                .as_ref()
                .unwrap()
                .choices
                .is_empty()
        );
        no_writes(&mut screen);
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .review
                .as_ref()
                .unwrap()
                .writing
        );
        replace(&mut screen, &mut state, 0, 0, WORDS);
        state.preview_answer(&screen, state.frame, &key).unwrap();
        state.update(&mut screen);
        let expected = if multiple {
            format!("Second\n{WORDS}")
        } else {
            WORDS.into()
        };
        assert!(
            state
                .view
                .as_ref()
                .unwrap()
                .reader
                .iter()
                .any(|p| p.text == expected)
        );
        read_all(&mut screen, &mut state, &key);
        submitted(&mut screen, &mut state, &key, Given::Text(expected));
    }
}

// [queue.answer-once] The preview shows the label and custom text.
// The client needs the index and text separately for the same answer.
#[test]
fn a_checked_native_answer_keeps_its_index_through_review() {
    let (mut screen, mut state) = open();
    replace(&mut screen, &mut state, 0, 0, PROMPT);
    let mut item = screen.home.needs[1].clone();
    item.reply = Reply::Several {
        answers: options(true),
    };
    item.seen = vapor_proto::below::terminal_version(1, 2, true);
    screen.home.needs = vec![item];
    screen.effects();
    state.update(&mut screen);
    let key = begin(&mut screen, &mut state);
    for index in [1, 3] {
        state.choose(&mut screen, state.frame, &key, index).unwrap();
        state.update(&mut screen);
    }
    replace(&mut screen, &mut state, 0, 0, "Write one");
    state.preview_answer(&screen, state.frame, &key).unwrap();
    state.update(&mut screen);
    assert!(
        state
            .view
            .as_ref()
            .unwrap()
            .reader
            .iter()
            .any(|p| p.text == "Second\nWrite one")
    );
    read_all(&mut screen, &mut state, &key);
    submitted(
        &mut screen,
        &mut state,
        &key,
        Given::WithText {
            picks: vec![1],
            text: "Write one".into(),
        },
    );
}

// [queue.changed] [screen.guard]
#[test]
fn cancel_reopens_the_same_draft_but_a_new_question_cannot_take_it() {
    let (mut screen, mut state, first) = start(Reply::Text);
    replace(&mut screen, &mut state, 0, 0, WORDS);
    let revision = state.revision;
    state
        .handle(&mut screen, Intent::Cancel { key: first.clone() })
        .unwrap();
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().draft.text, PROMPT);
    let second = begin(&mut screen, &mut state);
    assert_ne!(first, second);
    assert_eq!(state.view.as_ref().unwrap().draft.text, WORDS);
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
    assert!(state.preview_answer(&screen, state.frame, &first).is_err());
    state.preview_answer(&screen, state.frame, &second).unwrap();
    state.update(&mut screen);
    read_all(&mut screen, &mut state, &second);
    state.choose(&mut screen, state.frame, &second, 0).unwrap();
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().draft.text, WORDS);
    screen.home.needs[0].seen.push('x');
    assert!(state.preview_answer(&screen, state.frame, &second).is_err());
    assert!(
        state
            .handle(
                &mut screen,
                Intent::Undo {
                    revision: state.revision,
                    redo: false
                }
            )
            .is_err()
    );
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().draft.text, PROMPT);
    begin(&mut screen, &mut state);
    assert!(state.view.as_ref().unwrap().draft.text.is_empty());
    no_writes(&mut screen);
}

// [queue.unsure] [screen.guard]
#[test]
fn ordinary_questions_can_be_long_but_sensitive_or_ambiguous_forms_stay_in_their_pane() {
    let mut need = sample::busy().needs[1].clone();
    need.text = "A long prompt.\n".repeat(120);
    need.reply = Reply::Text;
    assert!(queue::desktop_form(&need).is_some());
    for kind in [
        NeedKind::Permission,
        NeedKind::SignIn,
        NeedKind::CheckSession,
    ] {
        let mut other = need.clone();
        other.kind = kind;
        assert!(queue::desktop_form(&other).is_none());
    }
    for n in 0..8 {
        let mut other = need.clone();
        let mut answers = options(false);
        match n {
            0 => answers[1].id = "hello".into(),
            1 => answers[1].label = "First".into(),
            2 => answers[1].opens = true,
            3 => answers[1].covers = Some("all".into()),
            4 => other.care = true,
            5 => other.held = Some("Check".into()),
            6 => answers[0].id = "other".into(),
            _ => other.text = "x".repeat(65537),
        }
        other.reply = Reply::Several { answers };
        assert!(queue::desktop_form(&other).is_none());
    }
}

// [queue.changed] [screen.select] [screen.guard]
#[test]
fn the_same_checks_words_and_reversed_selection_follow_a_terminal_round_trip() {
    let (mut screen, mut state, key) = start(Reply::Several {
        answers: options(true),
    });
    for choice in [2, 0, 3] {
        state
            .choose(&mut screen, state.frame, &key, choice)
            .unwrap();
        state.update(&mut screen);
    }
    replace(&mut screen, &mut state, 0, 0, WORDS);
    let terminal = |state: &State, caret| Intent::Terminal {
        frame: state.frame,
        revision: state.revision,
        anchor: WORDS.len(),
        caret,
        route: Route::Requests,
    };
    assert!(state.handle(&mut screen, terminal(&state, 10)).is_err());
    assert!(state.review.is_some());
    state.handle(&mut screen, terminal(&state, 0)).unwrap();
    state.update(&mut screen);
    assert_eq!(screen.focus, Which::Queue);
    let item = &screen.home.needs[0];
    let queue = &screen.parts[Which::Queue as usize];
    assert_eq!(queue.desktop_selected(item), Some(5));
    let field = queue.desktop_words(item).unwrap();
    assert_eq!(field.text(), WORDS);
    assert_eq!((field.anchor(), field.at()), (WORDS.len(), 0));
    state
        .handle(
            &mut screen,
            Intent::Overview {
                width: 681,
                zoom: 130,
                compact: false,
            },
        )
        .unwrap();
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.question && view.draft.editable);
    assert_eq!(view.controls.page, 3);
    assert_eq!(view.draft.text, PROMPT);
    let next = begin(&mut screen, &mut state);
    assert_ne!(next, key);
    let panel = state.view.as_ref().unwrap().review.as_ref().unwrap();
    assert_eq!(panel.selected, [0, 2]);
    assert!(!panel.ready);
    state.choose(&mut screen, state.frame, &next, 3).unwrap();
    state.update(&mut screen);
    let draft = &state.view.as_ref().unwrap().draft;
    assert_eq!(draft.text, WORDS);
    assert_eq!((draft.anchor, draft.caret), (WORDS.len(), 0));
    no_writes(&mut screen);
}

// [screen.select] [prompt.names]
#[test]
fn returning_from_a_terminal_list_does_not_leave_a_read_only_prompt() {
    for part in [Which::Queue, Which::Missions, Which::Usage, Which::Sessions] {
        let (mut screen, mut state) = open();
        screen.move_to(part);
        state.update(&mut screen);
        assert!(state.view.as_ref().unwrap().draft.editable);
        replace(&mut screen, &mut state, 0, 0, PROMPT);
        assert_eq!(screen.desktop_draft().text, PROMPT);
        assert_eq!(screen.focus, part);
    }
}

// [screen.select] [queue.changed] [screen.guard]
#[test]
fn switching_apps_retains_the_whole_answer_but_no_authority_to_send() {
    let (mut screen, mut state, key) = start(Reply::Several {
        answers: options(true),
    });
    for choice in [0, 1, 2, 1, 3] {
        state
            .choose(&mut screen, state.frame, &key, choice)
            .unwrap();
        state.update(&mut screen);
    }
    replace(&mut screen, &mut state, 0, 0, WORDS);
    let prior = state.frame;
    state
        .handle(&mut screen, Intent::Visible { active: false })
        .unwrap();
    state.update(&mut screen);
    assert!(state.preview_answer(&screen, state.frame, &key).is_err());
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    state
        .handle(&mut screen, Intent::Visible { active: true })
        .unwrap();
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.review.as_ref().unwrap().writing);
    assert_eq!(view.review.as_ref().unwrap().selected, [0, 2]);
    assert_eq!(view.draft.text, WORDS);
    assert!(state.preview_answer(&screen, prior, &key).is_err());
    state.preview_answer(&screen, state.frame, &key).unwrap();
    state.update(&mut screen);
    read_all(&mut screen, &mut state, &key);
    for active in [false, true] {
        state
            .handle(&mut screen, Intent::Visible { active })
            .unwrap();
        state.update(&mut screen);
    }
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    let fresh = begin(&mut screen, &mut state);
    assert_ne!(fresh, key);
    let panel = state.view.as_ref().unwrap().review.as_ref().unwrap();
    assert!(!panel.ready && !panel.writing);
    assert_eq!(panel.selected, [0, 2]);
    state.choose(&mut screen, state.frame, &fresh, 3).unwrap();
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().draft.text, WORDS);
    // A new version never inherits the checked choices or editor.
    state
        .handle(&mut screen, Intent::Visible { active: false })
        .unwrap();
    screen.home.needs[0].seen.push('x');
    state.update(&mut screen);
    state
        .handle(&mut screen, Intent::Visible { active: true })
        .unwrap();
    state.update(&mut screen);
    assert_eq!(state.view.as_ref().unwrap().draft.text, PROMPT);
    assert_eq!(
        screen.parts[Which::Queue as usize].desktop_selected(&screen.home.needs[0]),
        Some(0)
    );
    no_writes(&mut screen);
}

fn decision() -> (Screen, State, String) {
    let (mut screen, mut state) = open();
    replace(&mut screen, &mut state, 0, 0, PROMPT);
    let mut need = sample::busy().needs[0].clone();
    assert_eq!(need.kind, NeedKind::Permission);
    let Reply::One { answers } = &mut need.reply else {
        unreachable!()
    };
    answers.push(Answer {
        id: "allow_always".into(),
        label: "Always allow".into(),
        covers: Some("View the notes in /src/茶\nincluding updates".into()),
        opens: false,
    });
    need.care = true;
    need.unchecked = true;
    need.held = None;
    need.detail = Some("The task is still open.".into());
    need.text = "make **check** &&\n  verify --location '茶'".repeat(40);
    screen.home.needs = vec![need];
    screen.effects();
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    assert!(view.permission && !view.question);
    assert!(
        state
            .review_offer(&screen, state.frame, state.revision, review::Kind::Question)
            .is_err()
    );
    state
        .review_offer(
            &screen,
            state.frame,
            state.revision,
            review::Kind::Permission,
        )
        .unwrap();
    state.update(&mut screen);
    let view = state.view.as_ref().unwrap();
    let panel = view.review.as_ref().unwrap();
    assert!(panel.permission && !panel.ready && panel.selected.is_empty());
    assert_eq!(panel.confirm, "Send decision");
    assert!(panel.picked.is_none() && !panel.writing);
    assert_eq!(panel.choices.len(), 3);
    assert!(
        view.reader
            .iter()
            .any(|p| p.text == screen.home.needs[0].text && p.role == 4)
    );
    assert!(
        view.reader
            .iter()
            .any(|p| p.text.starts_with("High-risk permission"))
    );
    assert!(
        view.reader
            .iter()
            .any(|p| p.text.contains("could not verify"))
    );
    let key = panel.key.clone();
    (screen, state, key)
}

// [queue.person-answers] [queue.answer-once] [screen.guard]
#[test]
fn a_permission_needs_a_fresh_read_of_the_whole_decision_after_every_choice() {
    let (mut screen, mut state, key) = decision();
    read_all(&mut screen, &mut state, &key);
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    let frame = state.frame;
    state.choose(&mut screen, frame, &key, 2).unwrap();
    state.update(&mut screen);
    assert!(state.choose(&mut screen, frame, &key, 0).is_err());
    let view = state.view.as_ref().unwrap();
    assert_eq!(
        view.reader
            .iter()
            .filter(|p| p.text.contains("including updates"))
            .count(),
        2
    );
    assert!(!view.review.as_ref().unwrap().ready);
    state
        .exposed(&screen, state.frame, &key, Some(visible(25, 100)))
        .unwrap();
    screen.ms += presentation::HOLD_MS;
    state.update(&mut screen);
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    read_all(&mut screen, &mut state, &key);
    state.choose(&mut screen, state.frame, &key, 1).unwrap();
    state.update(&mut screen);
    assert!(state.confirm(&mut screen, state.frame, &key).is_err());
    no_writes(&mut screen);
    read_all(&mut screen, &mut state, &key);
    submitted(
        &mut screen,
        &mut state,
        &key,
        Given::One("reject_once".into()),
    );
}

// [queue.changed] Changing even an unchosen scope invalidates the receipt.
#[test]
fn changed_permissions_cannot_reuse_the_old_selection() {
    for change in 0..7 {
        let (mut screen, mut state, key) = decision();
        state.choose(&mut screen, state.frame, &key, 0).unwrap();
        state.update(&mut screen);
        read_all(&mut screen, &mut state, &key);
        let need = &mut screen.home.needs[0];
        let Reply::One { answers } = &mut need.reply else {
            unreachable!()
        };
        match change {
            0 => need.text.push('!'),
            1 => answers[2].covers = Some("A wider scope".into()),
            2 => need.seen.push('!'),
            3 => answers.swap(0, 1),
            4 => need.held = Some("Wait".into()),
            5 => need.care = false,
            _ => need.unchecked = false,
        }
        assert!(state.confirm(&mut screen, state.frame, &key).is_err());
        state.update(&mut screen);
        assert!(state.view.as_ref().unwrap().review.is_none());
        no_writes(&mut screen);
        assert_eq!(screen.desktop_draft().text, PROMPT);
    }
}

// [queue.unsure] [queue.person-answers]
#[test]
fn a_client_only_or_ambiguous_menu_never_offers_a_native_decision() {
    let mut base = sample::busy().needs[0].clone();
    base.held = None;
    assert!(queue::desktop_form(&base).is_some());
    for change in 0..12 {
        let mut need = base.clone();
        let Reply::One { answers } = &mut need.reply else {
            unreachable!()
        };
        match change {
            0 => need.reply = Reply::Pane,
            1 => answers[0].label = "Reject".into(),
            2 => answers[0].opens = true,
            3 => answers[0].covers = Some("More than one".into()),
            4 => answers[0].id = "other".into(),
            5 => need.text.push('\u{202e}'),
            6 => need.detail = Some("\0".into()),
            7 => need.from = "  ".into(),
            8 => need.held = Some("Look in the client".into()),
            9 => answers.truncate(1),
            10 => answers.push(Answer {
                id: "allow_always".into(),
                label: "Always allow".into(),
                opens: false,
                covers: None,
            }),
            _ => answers.push(answers[1].clone()),
        }
        assert!(queue::desktop_form(&need).is_none(), "{change}");
    }
}

// [queue.unsure] Every part of a native decision must have a visible reading.
#[test]
fn invisible_request_author_detail_or_scope_stays_in_the_original_pane() {
    let (s, _, _) = decision();
    let base = &s.home.needs[0];
    assert!(queue::desktop_form(base).is_some());
    for ch in [
        '\u{ad}',
        '\u{34f}',
        '\u{61c}',
        '\u{115f}',
        '\u{180e}',
        '\u{200b}',
        '\u{200c}',
        '\u{200d}',
        '\u{200e}',
        '\u{200f}',
        '\u{2060}',
        '\u{2061}',
        '\u{2062}',
        '\u{2063}',
        '\u{2064}',
        '\u{2065}',
        '\u{2800}',
        '\u{feff}',
        '\u{fff9}',
        '\r',
        '\u{e0030}',
    ] {
        for field in 0..4 {
            for text in [ch.to_string(), format!("one{ch}two")] {
                let mut need = base.clone();
                match field {
                    0 => need.from = text,
                    1 => need.text = text,
                    2 => need.detail = Some(text),
                    _ => {
                        let Reply::One { answers } = &mut need.reply else {
                            unreachable!()
                        };
                        answers.last_mut().unwrap().covers = Some(text);
                    }
                }
                assert!(queue::desktop_form(&need).is_none(), "{field} {ch:?}");
            }
        }
    }
    let mut need = base.clone();
    need.text = "\u{fe0f}".into();
    assert!(queue::desktop_form(&need).is_none());
    need.text = "check cafe\u{301}\n  --name 茶".into();
    assert!(queue::desktop_form(&need).is_some());
}
