// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::below::{opencode_version, terminal_version};

fn answer(id: &str, label: &str) -> Answer {
    Answer {
        id: id.into(),
        label: label.into(),
        covers: None,
        opens: false,
    }
}

// Match the options in the terminal readers and the OpenCode broker.
// A hook or broker sends a prompt with no terminal menu to remove.
pub(in crate::screen) fn field(client: Client) -> Need {
    let (text, seen) = match client {
        Client::Codex => (
            "Which target?\n\n› 1. Tablet\n2. Phone\n3. Other\nenter submit  ⌃] skip  ⇧→ main prompt",
            terminal_version(1, 1, false),
        ),
        Client::Claude => (
            "Which target?\n\nTablet\n\nPhone",
            terminal_version(1, 1, true),
        ),
        Client::Grok | Client::Antigravity => (
            "Which target?\n\nTablet\nPhone",
            terminal_version(1, 1, true),
        ),
        Client::OpenCode => ("Device · 1 of 2\nWhich target?", opencode_version(1, true)),
    };
    let (id, first, second) = if client == Client::OpenCode {
        (format!("native-{:032x}", 1), "0", "1")
    } else {
        ("build".into(), "pick-1", "pick-2")
    };
    Need {
        id,
        client: Some(client),
        seen,
        text: text.into(),
        reply: Reply::One {
            answers: vec![
                answer(first, "Tablet"),
                answer(second, "Phone"),
                answer("other", "Write an answer…"),
            ],
        },
        ..editor()
    }
}

fn neighbor() -> Need {
    let mut other = sample::busy().needs.remove(1);
    other.session = Some("s2".into());
    other
}

fn queue_text(screen: &mut Screen) -> String {
    screen
        .frame()
        .rows
        .iter()
        .filter(|r| r.which == Which::Queue && r.region == Region::Main)
        .flat_map(|r| &r.spots)
        .filter_map(|s| match &s.what {
            What::Words(words, _) => Some(words.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// [queue.first] [queue.show-all] The first occurrence of a choice is
// tappable. Reading an open question requires no trip to the client.
#[test]
fn every_client_shows_the_prompt_and_the_buttons_once() {
    for client in Client::ALL {
        for cols in [40, 60, 80, 120, 220] {
            let need = field(client);
            let mut screen = on_a_day(requests([need.clone(), neighbor()]), cols, 32);
            hold(&mut screen, 0);
            assert!(actions(&mut screen).is_empty());
            let shown = queue_text(&mut screen);
            assert!(
                shown.contains("Which target?"),
                "{client:?} {cols}\n{shown}"
            );
            assert_eq!(
                shown.matches("Phone").count(),
                1,
                "{client:?} {cols}\n{shown}"
            );
            let phone = tap_words(screen.frame(), "Phone").unwrap();
            screen.input(phone, 1_000);
            let Reply::One { answers } = need.reply else {
                unreachable!()
            };
            assert_eq!(
                actions(&mut screen),
                [HomeRequest::Answer {
                    need: need.id,
                    seen: need.seen,
                    given: Given::One(answers[1].id.clone()),
                }],
                "{client:?} {cols}\n{shown}"
            );
            let next = queue_text(&mut screen);
            assert!(next.contains("Postgres"), "{client:?} {cols}\n{next}");
        }
    }
}

// [queue.next] A new request can move ahead of the question being read,
// even before the person has clicked anything in Needs you.
#[test]
fn a_feed_reorder_cannot_change_the_expanded_question() {
    for client in Client::ALL {
        for cols in [40, 80, 120, 220] {
            let need = field(client);
            let mut screen = on_a_day(requests([need.clone(), neighbor()]), cols, 32);
            hold(&mut screen, 0);
            assert!(actions(&mut screen).is_empty());
            screen.daemon(all(requests([neighbor(), need])), 1_000);
            let shown = queue_text(&mut screen);
            assert!(
                shown.contains("Other…") && !shown.contains("Postgres"),
                "{client:?} {cols}\n{shown}"
            );
            assert!(actions(&mut screen).is_empty());
            assert_eq!(screen.focus, Which::Prompt);
            assert!(press(&mut screen, Code::Down, 2_000).is_empty());
            assert_eq!(screen.focus, Which::Queue);
            let shown = queue_text(&mut screen);
            assert!(shown.contains("Phone"), "{client:?} {cols}\n{shown}");
        }
    }
}

// [queue.person-answers] [queue.changed] An open write-in and an
// interrupted edit stay with their own question and version.
#[test]
fn writing_survives_a_resize_and_a_new_neighbor() {
    for client in Client::ALL {
        let need = field(client);
        let mut screen = on_a_day(requests([need.clone(), neighbor()]), 40, 30);
        hold(&mut screen, 0);
        let edit = tap_words(screen.frame(), "Other…").unwrap();
        screen.input(edit, 1_000);
        screen.input(Input::Paste("Watch".into()), 1_500);
        screen.resize(120, 32);
        screen.daemon(all(requests([neighbor(), need.clone()])), 2_000);
        let shown = queue_text(&mut screen);
        assert!(
            shown.contains("Watch") && shown.contains("Phone"),
            "{client:?}\n{shown}"
        );
        assert!(actions(&mut screen).is_empty());
        screen.input(Input::Key(Key::plain(Code::Enter)), 3_000);
        assert_eq!(
            actions(&mut screen),
            [HomeRequest::Answer {
                need: need.id,
                seen: need.seen,
                given: Given::Text("Watch".into()),
            }],
            "{client:?}\n{shown}"
        );
        assert!(queue_text(&mut screen).contains("Postgres"));
    }
}

// [queue.person-answers] A direct ask can borrow a shortcut's wording.
// Neither the wording nor a list in the question is a terminal control.
#[test]
fn mailbox_prompts_and_answers_are_literal_on_every_client() {
    for client in Client::ALL {
        let need = Need {
            id: "ask".into(),
            seen: "135".into(),
            text: "Keep both examples?\n\nShow question\nNext option".into(),
            reply: Reply::One {
                answers: vec![answer("0", "Show question"), answer("1", "Next option")],
            },
            ..field(client)
        };
        assert_eq!(queue::display_text(&need), need.text);
        let mut screen = on_a_day(requests([need.clone(), neighbor()]), 80, 32);
        hold(&mut screen, 0);
        assert!(actions(&mut screen).is_empty());
        screen.input(Input::Key(Key::plain(Code::Down)), 1_000);
        screen.input(Input::Key(Key::plain(Code::Enter)), 2_000);
        assert_eq!(
            actions(&mut screen),
            [HomeRequest::Answer {
                need: need.id,
                seen: need.seen,
                given: Given::One("0".into()),
            }],
            "{client:?}"
        );
    }
}

// [queue.show-all] Keep every word that isn't on a button.
#[test]
fn only_matching_terminal_options_can_be_omitted() {
    for client in [Client::Claude, Client::Grok, Client::Antigravity] {
        let mut need = field(client);
        let Reply::One { mut answers } = need.reply else {
            unreachable!()
        };
        answers[0].id = "0".into();
        answers[1].id = "1".into();
        answers[2] = answer(vapor_proto::home::EDIT_DRAFT, "Edit draft…");
        need.reply = Reply::Several { answers };
        assert_eq!(queue::display_text(&need), "Which target?");
        for alter in [
            |n: &mut Need| n.text = n.text.replace("Tablet", "Tablet\nIncludes a pen"),
            |n: &mut Need| n.text.push_str("\nWith a case"),
            |n: &mut Need| n.seen = vapor_proto::below::native_version(1, false),
            |n: &mut Need| n.kind = NeedKind::Permission,
            |n: &mut Need| n.reply = Reply::Pane,
            |n: &mut Need| n.unchecked = true,
            |n: &mut Need| {
                if let Reply::Several { answers } = &mut n.reply {
                    answers.swap(0, 1)
                }
            },
        ] {
            let mut changed = need.clone();
            alter(&mut changed);
            assert_eq!(queue::display_text(&changed), changed.text, "{client:?}");
        }
    }
}

// [queue.changed] Losing the feed hides the choices. Reconnecting
// must not open a different session's queued editor over this question.
#[test]
fn a_new_codex_preview_waits_while_another_question_returns() {
    for client in Client::ALL {
        let need = field(client);
        let mut screen = on_a_day(requests([need.clone()]), 60, 30);
        hold(&mut screen, 0);
        let preview = Need {
            id: "other".into(),
            session: Some("s2".into()),
            ..queued()
        };
        screen.daemon(
            FromDaemon::Offline {
                words: "Disconnected".into(),
                stuck: true,
            },
            500,
        );
        assert!(!queue_text(&mut screen).contains("Tablet"));
        assert!(actions(&mut screen).is_empty());
        screen.daemon(all(requests([preview.clone(), need])), 1_000);
        hold(&mut screen, 1_000);
        let shown = queue_text(&mut screen);
        assert!(shown.contains("Tablet"), "{client:?}\n{shown}");
        assert!(actions(&mut screen).is_empty());
        screen.daemon(all(requests([preview.clone()])), 2_000);
        hold(&mut screen, 2_000);
        assert_eq!(actions(&mut screen), [reveal(&preview)]);
    }
}

// [queue.next] Entering from below lands on the bottom visible row,
// even when a reorder pushed the open question past the first page.
#[test]
fn entering_from_below_finds_the_bottom_of_the_displayed_queue() {
    for client in Client::ALL {
        for cols in [40, 80, 120, 220] {
            let need = field(client);
            let name = queue::key(&need);
            let mut screen = on_a_day(requests([need.clone()]), cols, 32);
            hold(&mut screen, 0);
            let others = (0..8).map(|i| Need {
                id: format!("peer-{i}"),
                ..neighbor()
            });
            screen.daemon(all(requests(others.chain([need]))), 1_000);
            assert!(queue_text(&mut screen).contains("Phone"));
            assert_eq!(screen.focus, Which::Prompt);
            assert_eq!(screen.lines(Which::Queue).last().unwrap().key, name);
            screen.move_from(Which::Queue, From::Below);
            let lines = screen.lines(Which::Queue);
            let selected = lines.iter().find(|row| row.marked).unwrap();
            assert_eq!(selected.key, name, "{client:?} {cols}");
            assert!(actions(&mut screen).is_empty());
        }
    }
}

fn tap_heading(screen: &mut Screen, now: u64) {
    let heading = screen
        .frame()
        .rows
        .iter()
        .find(|row| {
            row.which == Which::Queue && row.region == Region::Main && row.form == Form::Rule
        })
        .expect("queue heading");
    let tap = Input::Tap {
        col: 10,
        row: heading.y,
    };
    screen.input(tap, now);
}

// [queue.next] The heading cannot select a neighbor in the gap
// between a withdrawn Codex preview and its replacement.
#[test]
fn tapping_the_heading_waits_for_an_opening_question() {
    let (mut screen, _) = opened_preview();
    screen.daemon(all(requests([withdrawn(), neighbor()])), 800);
    assert!(queue_text(&mut screen).contains("Opening question"));
    tap_heading(&mut screen, 1_500);
    let shown = queue_text(&mut screen);
    assert!(
        shown.contains("Opening question") && !shown.contains("Postgres"),
        "{shown}"
    );
    assert!(actions(&mut screen).is_empty());
    screen.daemon(all(requests([neighbor(), editor()])), 2_000);
    assert!(queue_text(&mut screen).contains("Tablet"));
    assert!(actions(&mut screen).is_empty());
}

// [queue.next] Expanding the list keeps the current question open
// even when a feed refresh moved another one to the top.
#[test]
fn tapping_the_heading_preserves_the_expanded_question() {
    for client in Client::ALL {
        for count in [1, 5] {
            let need = field(client);
            let mut screen = on_a_day(requests([need.clone()]), 80, 32);
            hold(&mut screen, 0);
            let others = (0..count).map(|i| Need {
                id: format!("peer-{i}"),
                ..neighbor()
            });
            screen.daemon(all(requests(others.chain([need]))), 1_000);
            for now in [2_000, 3_000] {
                assert!(queue_text(&mut screen).contains("Phone"));
                tap_heading(&mut screen, now);
                assert_eq!(screen.focus, Which::Queue);
                let shown = queue_text(&mut screen);
                assert!(shown.contains("Phone"), "{client:?} {count}\n{shown}");
                assert!(actions(&mut screen).is_empty());
            }
        }
    }
}

// [queue.show-all] When the side pane cannot fit all the buttons,
// scrolling through its text must still reach the printed options.
#[test]
fn the_side_preview_keeps_every_printed_option_when_buttons_do_not_fit() {
    for client in Client::ALL {
        let need = field(client);
        let name = queue::key(&need);
        let mut screen = on_a_day(requests([neighbor(), need.clone()]), 220, 32);
        hold(&mut screen, 0);
        for rows in [4, 40] {
            let cx = Cx {
                rows,
                width: 60,
                ..screen.cx(Which::Queue)
            };
            let lines = screen.parts[Which::Queue as usize].preview(&name, &screen.home, &cx);
            let text = lines.iter().map(Line::text).collect::<Vec<_>>().join("\n");
            assert!(text.contains("Which target?"), "{client:?} {rows}\n{text}");
            if rows == 4 {
                assert!(text.contains(&need.text), "{client:?} {rows}\n{text}");
            } else {
                for option in ["Tablet", "Phone"] {
                    assert_eq!(text.matches(option).count(), 1, "{client:?} {rows}\n{text}");
                }
            }
        }
        assert!(actions(&mut screen).is_empty());
    }
}
