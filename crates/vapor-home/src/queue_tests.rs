// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::keys::{Input, Parser};
use crate::layout::{Frame, Spot, What};
use crate::link::FromDaemon;
use crate::run::Exit;
use crate::sample;
use crate::screen::{self, Effect, Screen};
use crate::view::Which;
use crate::voice::{State, Voice};
use proptest::prelude::*;
use std::collections::HashSet;
use vapor_proto::home::{
    Answer, Client, HomeEvent, MomentKind, Outlook, Recent, Refusal, SessionState,
};

#[path = "queue/decision_tests.rs"]
mod decisions;

const NOW: Secs = 1_797_962_400;
/// The space between the margins of a pane with 80 columns, and with 40.
const WIDE: u16 = 76;
const PHONE: u16 = 37;

fn cx(width: u16) -> Cx {
    Cx {
        width,
        rows: 24,
        focused: true,
        now: NOW,
        utc_offset: 0,
        pictures: false,
        room: None,
        tall: false,
        foot: true,
        tiles: false,
        beside: None,
    }
}

/// The left column of a pane with a preview. The queue may take so many rows in it.
fn column(room: u16) -> Cx {
    Cx {
        rows: 88,
        room: Some(room),
        tall: true,
        beside: Some((62, 40)),
        ..cx(56)
    }
}

fn answers(answers: &[(&str, &str)]) -> Vec<Answer> {
    let answers = answers.iter().map(|(id, label)| Answer {
        id: (*id).into(),
        label: (*label).into(),
        covers: None,
        opens: false,
    });
    answers.collect()
}

fn need(id: &str, from: &str, text: &str, reply: Reply) -> Need {
    Need {
        decision: None,
        id: id.into(),
        kind: NeedKind::Question,
        from: from.into(),
        client: Some(Client::Codex),
        session: Some(format!("{id}-session")),
        mission: None,
        text: text.into(),
        detail: None,
        held: None,
        care: false,
        unchecked: false,
        failed: false,
        reply,
        since: NOW - 240,
        until: None,
        seen: "1".into(),
    }
}

fn keys() -> Need {
    let text = "Run ./scripts/rotate-keys.sh --env staging --dry-run";
    let reply = Reply::One {
        answers: answers(&[("allow_once", "Allow once"), ("reject_once", "Reject")]),
    };
    Need {
        kind: NeedKind::Permission,
        ..need("keys", "Rotate the signing keys", text, reply)
    }
}

// [queue.unsure] A review can ask for approval. Never hide what it covers.
#[test]
fn review_requests_that_need_care_keep_the_exact_command() {
    let text = "Approve [release](build-prod) for **Tuesday**?";
    for (care, unchecked) in [(true, false), (false, true), (false, false)] {
        let need = Need {
            kind: NeedKind::Review,
            care,
            unchecked,
            text: text.into(),
            detail: Some(text.into()),
            ..keys()
        };
        let expected = if care || unchecked {
            text
        } else {
            "Approve release for Tuesday?"
        };
        for rows in [request_rows(&need, 80), details(&need, 80, Tone::Dim)] {
            assert_eq!(rows[0].text(), expected);
        }
    }
}

fn store() -> Need {
    let text = "Which store should hold the counters?";
    let reply = Reply::One {
        answers: answers(&[("0", "Redis"), ("1", "Postgres"), ("other", "Other…")]),
    };
    need("store", "Add rate limits", text, reply)
}

fn branches() -> Need {
    let reply = Reply::One {
        answers: answers(&[
            ("apply", "Apply these changes to the shared branch"),
            ("keep", "Keep the current branch as it is"),
            ("other", "Other…"),
        ]),
    };
    need("branch", "Pick a branch", "Which branch?", reply)
}

fn name() -> Need {
    let text = "What should the page be called?";
    need("name", "Name the new page", text, Reply::Text)
}

fn login() -> Need {
    let text = "Signed out. Sign in to continue.";
    need("login", "Compare two libraries", text, Reply::Pane)
}

fn home(needs: impl IntoIterator<Item = Need>) -> Home {
    let mut home = Home::empty();
    home.needs = needs.into_iter().collect();
    home
}

/// The highlight has just come down from the prompt.
fn entered(home: &Home) -> Queue {
    let mut queue = Queue::default();
    queue.enter(From::Above, home, &cx(WIDE));
    queue
}

/// `>` is the highlight, `_` the text cursor, `!` the ground of a request, `[ ]` the pill, and
/// `|` stands before what is at the right end.
fn drawn(lines: Vec<Line>) -> String {
    let words = |pieces: &[Piece]| -> String {
        let words = pieces.iter().map(|piece| match piece {
            Piece::Text {
                text,
                tone: Tone::On,
                ..
            } => format!("[{}]", text.trim()),
            Piece::Text { text, .. } => text.clone(),
            Piece::Bar { .. }
            | Piece::Curve(_)
            | Piece::Preview { .. }
            | Piece::Mark(_)
            | Piece::Switch { .. }
            | Piece::Keycap(_) => String::new(),
        });
        words.collect()
    };
    let rows = lines.into_iter().map(|line| {
        let mark = match (line.cursor, line.marked, line.ground) {
            (Some(_), ..) => '_',
            (None, true, _) => '>',
            (None, false, Ground::Alarm) => '!',
            (None, false, _) => ' ',
        };
        let indent = " ".repeat(line.indent.into());
        let right = words(&line.right);
        let bar = if right.is_empty() { "" } else { " |" };
        let row = format!("{mark}{indent}{}{bar}{right}", words(&line.left));
        row.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

fn draw(queue: &Queue, home: &Home, width: u16) -> String {
    drawn(queue.lines(home, &cx(width)))
}

// [screen.rows] [queue.person-answers]
#[test]
fn wrapped_choices_follow_the_displayed_rows_before_the_next_request() {
    let home = home([branches(), store()]);
    let mut queue = entered(&home);
    let pane = cx(46);
    for (code, selected) in [
        (Code::Down, "[Keep the current branch as it is]"),
        (Code::Right, "[Other…]"),
        (Code::Up, "[Apply these changes to the shared branch]"),
        (Code::Down, "[Keep the current branch as it is]"),
        (Code::Right, "[Other…]"),
        (Code::Down, "[Open]"),
        (Code::Left, "[Later]"),
        (Code::Up, "[Keep the current branch as it is]"),
    ] {
        assert_eq!(press_in(&mut queue, &home, &[code], &pane), Did::Done);
        let rows = draw(&queue, &home, pane.width);
        assert!(
            rows.contains(selected),
            "{code:?} expected {selected}\n{rows}"
        );
    }
    press_in(&mut queue, &home, &[Code::Down, Code::Down], &pane);
    assert!(draw(&queue, &home, pane.width).contains("[Redis]"));
}

// [screen.rows] [queue.changed] [queue.person-answers]
#[test]
fn wrapped_choices_need_a_fresh_selection_after_the_question_changes() {
    let mut home = home([Need {
        care: true,
        ..branches()
    }]);
    let mut queue = entered(&home);
    let pane = cx(46);
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        say(CHOOSE_ROWS)
    );
    assert_eq!(press_in(&mut queue, &home, &[Code::Down], &pane), Did::Done);
    assert_eq!(queue.on, Some(Choice::Answer(0)));
    assert_eq!(press_in(&mut queue, &home, &[Code::Down], &pane), Did::Done);
    assert_eq!(queue.on, Some(Choice::Answer(1)));
    home.needs[0].seen = "2".into();
    queue.changed(&home, &pane);
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        say(CHOOSE_ROWS)
    );
}

// [screen.rows] [queue.changed]
#[test]
fn wrapped_choices_reflow_after_a_resize_and_stay_with_their_request() {
    let mut home = home([branches(), store()]);
    let mut queue = entered(&home);
    let small = cx(PHONE);
    press_in(&mut queue, &home, &[Code::Down], &small);
    assert_eq!(queue.on, Some(Choice::Answer(1)));
    // The first answer takes two lines on a phone. Going back skips both.
    press_in(&mut queue, &home, &[Code::Up], &small);
    assert_eq!(queue.on, Some(Choice::Answer(0)));
    assert_eq!(press_in(&mut queue, &home, &[Code::Up], &small), Did::Pass);
    home.needs.swap(0, 1);
    queue.changed(&home, &small);
    press_in(&mut queue, &home, &[Code::Down], &small);
    assert_eq!(queue.on, Some(Choice::Answer(1)));
    let wide = cx(110);
    assert_eq!(press_in(&mut queue, &home, &[Code::Down], &wide), Did::Pass);
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &wide),
        answer("branch", Given::One("keep".into()))
    );
}

// [screen.rows] [queue.show-all]
#[test]
fn wrapped_choices_keep_the_editor_and_its_draft_while_scrolling() {
    let narrow = cx(30);
    for mut request in [name(), store()] {
        let text_only = request.reply == Reply::Text;
        request.text = "Please compare these. ".repeat(10);
        let home = home([request, keys()]);
        let mut queue = entered(&home);
        if !text_only {
            press(&mut queue, &home, &[Code::Right, Code::Right, Code::Enter]);
        }
        assert_eq!(queue.paste("My draft", &home, &cx(WIDE)), Did::Done);
        for key in [Code::PageDown, Code::PageUp] {
            let shown = draw(&queue, &home, narrow.width);
            assert!(
                shown.contains("My draft") && shown.contains("Next"),
                "{shown}"
            );
            assert_eq!(press_in(&mut queue, &home, &[key], &narrow), Did::Done);
            assert!(queue.page.is_none());
        }
        assert!(draw(&queue, &home, WIDE).contains("My draft"));
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &narrow),
            ask(said(&home.needs[0], "My draft"))
        );
    }
}

// [screen.rows] [queue.show-all]
#[test]
fn wrapped_choices_send_the_selected_answer_in_the_reader() {
    let mut request = branches();
    request.text = "Read this line.\n".repeat(45);
    let home = home([request]);
    let pane = cx(46);
    let mut queue = entered(&home);
    let shown = draw(&queue, &home, pane.width);
    assert!(shown.contains("Apply these changes") && shown.contains("Keep the current branch"));
    assert!(foot(&queue, &home, pane.width).contains("←↓→ choose · ↵ read"));
    press_in(&mut queue, &home, &[Code::Enter], &pane);
    press_in(&mut queue, &home, &[Code::Down], &pane);
    assert!(matches!(queue.page, Some(PageFocus::Row(0..45, _))));
    assert_eq!(queue.on, None);
    press_in(&mut queue, &home, &[Code::PageDown; 3], &pane);
    assert_eq!(press_in(&mut queue, &home, &[Code::Down], &pane), Did::Done);
    assert_eq!(queue.on, Some(Choice::Answer(1)));
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &pane),
        answer("branch", Given::One("keep".into()))
    );
}

/// A long question from a mission manager, and a short request after it. Beside a preview, its
/// first rows stand above choices that take four rows. Open mission has the last one to itself.
fn sheets(care: bool) -> Home {
    let reply = Reply::One {
        answers: answers(&[
            ("shrink", "Yes, shrink the photos to fit one sheet"),
            ("second", "No, print the photos on page two"),
            ("text", "Print the recipe text alone"),
            ("other", "Other…"),
        ]),
    };
    let text = format!(
        "Should a recipe that runs past one sheet keep its photos in print?\n{}",
        "The longest recipe fills a sheet before its photos.\n".repeat(16)
    );
    let request = Need {
        care,
        client: None,
        session: None,
        mission: Some("m0".into()),
        ..need("sheets", "Print the recipe book", &text, reply)
    };
    let mut home = home([request, store()]);
    home.missions = sample::busy().missions;
    home.missions[0].id = "m0".into();
    home
}

// [screen.widths] [queue.person-answers]
#[test]
fn wrapped_choices_beside_a_preview_follow_all_four_arrows() {
    let home = sheets(false);
    let mut queue = entered(&home);
    let pane = column(24);
    let shown = drawn(queue.lines(&home, &pane));
    assert!(shown.contains("more lines"), "{shown}");
    for (code, selected) in [
        (Code::Down, "[No, print the photos on page two]"),
        (Code::Down, "[Print the recipe text alone]"),
        (Code::Right, "[Other…]"),
        (Code::Down, "[Open mission]"),
        (Code::Up, "[Print the recipe text alone]"),
        (Code::Up, "[No, print the photos on page two]"),
        (Code::Up, "[Yes, shrink the photos to fit one sheet]"),
        (Code::Left, "[Yes, shrink the photos to fit one sheet]"),
    ] {
        assert_eq!(press_in(&mut queue, &home, &[code], &pane), Did::Done);
        let rows = drawn(queue.lines(&home, &pane));
        assert!(
            rows.contains(selected),
            "{code:?} expected {selected}\n{rows}"
        );
    }
    // Down leaves the item after its last row. The answers of the next one share a row.
    press_in(&mut queue, &home, &[Code::Down; 4], &pane);
    let next = drawn(queue.lines(&home, &pane));
    assert!(next.contains("[Redis]"), "{next}");
    assert!(!next.contains("Up next"), "{next}");
}

// [screen.widths] [queue.person-answers]
#[test]
fn the_heading_above_the_next_items_names_exactly_the_arrows_that_choose() {
    let home = sheets(true);
    let pane = column(24);
    let way = [
        (None, "↓ choose"),
        (Some(Code::Down), "↓ choose"),
        (Some(Code::Down), "↑↓ choose"),
        (Some(Code::Right), "↑↓ choose"),
        (Some(Code::Right), "↑↓ choose"),
        // Enter opens the field under Other…, and Up closes it.
        (Some(Code::Enter), "↑↓ switch"),
        (Some(Code::Up), "↑↓ choose"),
        (Some(Code::Down), "↑ choose"),
    ];
    let codes: Vec<_> = way.iter().filter_map(|(code, _)| *code).collect();
    for (n, (_, keys)) in way.iter().enumerate() {
        let codes = &codes[..n];
        let there = || {
            let mut queue = entered(&home);
            press_in(&mut queue, &home, codes, &pane);
            queue
        };
        let shown = drawn(there().lines(&home, &pane));
        let heading = format!("|{keys} · L later");
        assert!(shown.contains(&heading), "{codes:?} {heading}\n{shown}");
        for (arrow, code) in [('↑', Code::Up), ('↓', Code::Down)] {
            let mut queue = there();
            let before = queue.on;
            press_in(&mut queue, &home, &[code], &pane);
            let chosen = queue.is_at(&home.needs[0]) && queue.on != before;
            let named = keys.contains("choose") && keys.contains(arrow);
            assert_eq!(chosen, named, "{arrow} after {codes:?}\n{shown}");
        }
    }
}

// [screen.widths] [queue.person-answers]
#[test]
fn the_arrows_switch_items_while_a_spoken_answer_waits_for_its_last_words() {
    let home = home([branches(), store()]);
    let pane = column(24);
    let silent = drawn(entered(&home).lines(&home, &pane));
    assert!(silent.contains("|↓ choose · L later"), "{silent}");
    // The answer still waits when the person looks at the next item and comes back.
    for codes in [&[Code::Enter][..], &[Code::Enter, Code::Down, Code::Up]] {
        let (mut queue, voice) = speaking_to(&home, 2);
        press_in(&mut queue, &home, codes, &pane);
        assert_eq!(voice.now().state, State::Finishing, "{codes:?}");
        assert!(queue.is_at(&home.needs[0]));
        let shown = drawn(queue.lines(&home, &pane));
        assert!(shown.contains("|↑↓ switch · L later"), "{codes:?}\n{shown}");
        press_in(&mut queue, &home, &[Code::Down], &pane);
        assert!(queue.is_at(&home.needs[1]), "{codes:?}");
    }
}

// [screen.widths] [queue.person-answers]
#[test]
fn the_foot_and_enter_name_exactly_the_arrows_that_choose_a_first_answer() {
    for (need, width, keys) in [
        (branches(), 46, "←↓→ choose"),
        (branches(), 110, "←→ choose"),
        (store(), 46, "←→ choose"),
    ] {
        let home = home([Need { care: true, ..need }]);
        let foot = foot(&entered(&home), &home, width);
        assert!(foot.ends_with(keys), "{width}: {foot}");
        let enter = press_in(&mut entered(&home), &home, &[Code::Enter], &cx(width));
        let Did::And(Then::Say(said)) = enter else {
            panic!("{width}: {enter:?}");
        };
        for (arrow, code) in [
            ('←', Code::Left),
            ('↑', Code::Up),
            ('↓', Code::Down),
            ('→', Code::Right),
        ] {
            let mut queue = entered(&home);
            press_in(&mut queue, &home, &[code], &cx(width));
            let chosen = queue.on == Some(Choice::Answer(0));
            assert_eq!(chosen, foot.contains(arrow), "{width}: {arrow} in {foot}");
            assert_eq!(chosen, said.contains(arrow), "{width}: {arrow} in {said}");
        }
    }
}

/// The row with the highlight.
fn here(queue: &Queue, home: &Home, cx: &Cx) -> String {
    let drawn = drawn(queue.lines(home, cx));
    let row = drawn.lines().find(|row| row.starts_with('>'));
    row.unwrap_or_default().to_owned()
}

fn first_row(queue: &Queue, home: &Home) -> String {
    let drawn = draw(queue, home, WIDE);
    drawn.lines().next().unwrap_or_default().to_owned()
}

fn press(queue: &mut Queue, home: &Home, codes: &[Code]) -> Did {
    press_in(queue, home, codes, &cx(WIDE))
}

fn press_in(queue: &mut Queue, home: &Home, codes: &[Code], cx: &Cx) -> Did {
    let mut did = Did::Pass;
    for code in codes {
        did = queue.key(Key::plain(*code), home, cx);
    }
    did
}

/// Taps the first thing on screen that says this.
fn tap(queue: &mut Queue, home: &Home, words: &str) -> Did {
    let lines = queue.lines(home, &cx(WIDE));
    tap_in(queue, home, &lines, words, &cx(WIDE))
}

fn tap_in(queue: &mut Queue, home: &Home, lines: &[Line], words: &str, cx: &Cx) -> Did {
    let hit = lines.iter().find_map(|line| {
        let mut pieces = line.left.iter().chain(&line.right);
        pieces.find_map(|piece| match piece {
            Piece::Text { text, tap, .. } if text.trim() == words => {
                tap.as_ref().or(line.tap.as_ref())
            }
            _ => None,
        })
    });
    queue.tap_at(hit.expect(words), 0, home, cx)
}

/// Taps the heading.
fn tap_head(queue: &mut Queue, home: &Home) -> Did {
    let tap = queue.head(home, &cx(WIDE)).unwrap().tap.unwrap();
    queue.tap(&tap, home, &cx(WIDE))
}

/// The heading, or the foot, of a column with this width.
fn heading(queue: &Queue, home: &Home, width: u16) -> String {
    let head = queue.head(home, &cx(width)).unwrap();
    head.rows(width, false, true)[0].text()
}

fn foot(queue: &Queue, home: &Home, width: u16) -> String {
    let foot = queue.foot(home, &cx(width));
    fit::line(foot.left, foot.right, width).text()
}

fn answer(id: &str, given: Given) -> Did {
    ask(HomeRequest::Answer {
        need: id.into(),
        seen: "1".into(),
        given,
    })
}

fn say(words: &str) -> Did {
    Did::And(Then::Say(words.into()))
}

// [queue.first] [queue.next]
#[test]
fn one_item_is_open_and_the_others_have_a_row_each() {
    let home = home([keys(), store(), name(), login()]);
    let mut queue = entered(&home);
    let wide = "\
>! Rotate the signing keys |Cdx · 4m
   Run ./scripts/rotate-keys.sh --env staging --dry-run
   [Allow once]   Reject    Later    Open
 ? Add rate limits · Which store should hold the counters? |Cdx · 4m
 ? Name the new page · What should the page be called? |Cdx · 4m";
    assert_eq!(draw(&queue, &home, WIDE), wide);
    let phone = "\
>! Rotate the signing keys |Cdx · 4m
   Run ./scripts/rotate-keys.sh --env
       staging --dry-run

   [Allow once]  Reject   Later   Open";
    assert_eq!(draw(&queue, &home, PHONE), phone);

    // The heading counts all of them, and a tap on it shows them all.
    tap_head(&mut queue, &home);
    assert!(queue.open(), "it has the whole screen");
    let last = " ? Compare two libraries · Signed out. Sign in to continue. |Cdx · 4m";
    assert_eq!(draw(&queue, &home, WIDE), format!("{wide}\n{last}"));
    press(&mut queue, &home, &[Code::Down, Code::Down]);
    assert!(draw(&queue, &home, WIDE).contains("_  Write an answer    Later    Open"));
    assert_eq!(press(&mut queue, &home, &[Code::Esc]), Did::Done);
    assert!(!queue.open());

    // Without the list, the rows follow the highlight.
    press(&mut queue, &home, &[Code::Down]);
    let end = " ? Add rate limits · Which store should hold the counters? |Cdx · 4m
 ? Name the new page · What should the page be called? |Cdx · 4m
>? Compare two libraries |Cdx · 4m
   Signed out. Sign in to continue.  [Open]   Later";
    assert_eq!(draw(&queue, &home, WIDE), end);
    assert_eq!(draw(&Queue::default(), &Home::empty(), WIDE), "");
}

// [queue.first] [screen.foot]
#[test]
fn a_browser_step_does_not_count_as_a_sign_in() {
    let login = Need {
        kind: NeedKind::SignIn,
        ..login()
    };
    let mut browser = step();
    browser.text = "Select an element in Vapor Browser.".into();
    let home = home([browser, login]);
    let queue = entered(&home);
    assert!(heading(&queue, &home, 94).contains("1 sign-in · 1 browser step"));
    assert!(foot(&queue, &home, WIDE).contains("Browser"));
    assert!(draw(&queue, &home, PHONE).contains("Open browser"));
}

#[test]
fn the_heading_says_how_many_wait_for_what() {
    let sign_in = Need {
        kind: NeedKind::SignIn,
        ..login()
    };
    let home = home([keys(), store(), name(), sign_in]);
    let queue = entered(&home);
    let words = [
        (
            76,
            "! Needs you · 4  1 permission · 2 questions · 1 sign-in · ←↑↓→ ↵",
        ),
        (56, "! Needs you · 4  1 perm · 2 asks · 1 sign-in · ←↑↓→ ↵"),
        (51, "! Needs you · 4  1 perm · 2 asks · 1 sign-in"),
        (37, "! Needs you · 4"),
    ];
    for (width, words) in words {
        assert_eq!(heading(&queue, &home, width), words);
    }
    assert!(Queue::default().head(&Home::empty(), &cx(WIDE)).is_none());

    let mut many = home;
    for (n, kind) in [NeedKind::Usage, NeedKind::Review, NeedKind::Review]
        .into_iter()
        .enumerate()
    {
        many.needs.push(Need {
            id: format!("n{n}"),
            kind,
            ..login()
        });
    }
    let all = "1 permission · 2 questions · 1 sign-in · 1 usage · 2 to look at";
    assert!(heading(&queue, &many, 99).contains(all));
    let some = "! Needs you · 7  1 perm · 2 asks · 4 more";
    assert_eq!(heading(&queue, &many, 51), some);
}

// [screen.foot]
#[test]
fn the_foot_says_what_enter_does() {
    let mut home = script();
    home.sessions[0].login = Some("codex".into());
    home.usage = sample::busy().usage;
    home.usage.logins.truncate(1);
    home.usage.logins[0].id = "codex".into();
    home.usage.logins[0].name = "ann@example.com".into();
    home.needs[0].text = "make deploy".into();
    home.needs[0].detail = None;
    let mut store = store();
    store.session = home.needs[0].session.clone();
    home.needs.push(store);
    let mut queue = entered(&home);
    let mut after = |keys: &[Code], width| {
        press(&mut queue, &home, keys);
        foot(&queue, &home, width)
    };
    let all = "Permission · Allow once · ann@example.com  ↵ send";
    assert_eq!(after(&[], 60), all);
    assert_eq!(after(&[], 40), "Allow once · ann@example.com  ↵ send");
    assert_eq!(after(&[], 30), "Allow once  ↵ send");
    let later = "Permission · Behind the others · ann@example.com  ↵ later";
    assert_eq!(after(&[Code::Right, Code::Right], 60), later);
    let words = "Question · Your own words · ann@example.com  ↵ write";
    assert_eq!(after(&[Code::Down, Code::Right, Code::Right], 60), words);
    let written = "Your own words · ann@example.com  ↵ send · Esc back";
    assert_eq!(after(&[Code::Enter], 60), written);
}

#[test]
fn many_answers_stand_closer_together_when_that_saves_a_row() {
    let row = |labels: [(&str, &str); 4], cx: &Cx| {
        let answers = answers(&labels);
        let store = need("store", "Limits", "Which one?", Reply::One { answers });
        let home = home([store]);
        let row = drawn(entered(&home).lines(&home, cx));
        row.lines().last().unwrap().to_owned()
    };
    let stores = ["Redis", "Postgres", "In memory", "Other…"].map(|label| (label, label));
    let far = "Which one?  [Redis]   Postgres    In memory    Other…    Later    Open";
    assert!(row(stores, &cx(WIDE)).ends_with(far));
    let close = "   [Redis]  Postgres   In memory   Other…   Later   Open";
    assert_eq!(row(stores, &column(40)), close);
    // Here it saves none.
    let short = ["Yes", "No", "Why?", "Ask"].map(|label| (label, label));
    assert_eq!(row(short, &cx(PHONE)), "    Open");
}

#[test]
fn a_long_answer_has_rows_of_its_own_and_is_not_cut() {
    let long = "Use the new parser, and delete the old one with its tests";
    let reply = Reply::One {
        answers: answers(&[("0", "Keep both"), ("1", long), ("2", "Neither")]),
    };
    let home = home([need("parser", "Move the parser", "Which one stays?", reply)]);
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Right]);
    let phone = "\
>? Move the parser |Cdx · 4m
   Which one stays?

    Keep both

   [Use the new parser, and delete the]
   [old one with its tests]

    Neither    Later    Open";
    assert_eq!(draw(&queue, &home, PHONE), phone);
}

// [queue.next]
#[test]
fn enter_sends_the_highlighted_answer_and_the_next_item_follows() {
    let all = home([keys(), store()]);
    let mut queue = entered(&all);
    let letter = queue.key(Key::plain(Code::Char('y')), &all, &cx(WIDE));
    assert_eq!(letter, Did::Pass, "letters go to the prompt");
    let reject = answer("keys", Given::One("reject_once".into()));
    assert_eq!(press(&mut queue, &all, &[Code::Right, Code::Enter]), reject);
    let next = "\
>? Add rate limits |Cdx · 4m
   Which store should hold the counters?
   [Redis]   Postgres    Other…    Later    Open";
    assert_eq!(draw(&queue, &all, WIDE), next);
    let redis = answer("store", Given::One("0".into()));
    let keys = [Code::Tab, Code::Tab, Code::Left, Code::Left, Code::Enter];
    assert_eq!(press(&mut queue, &all, &keys), redis);
    assert_eq!(heading(&queue, &all, WIDE), "✓ All clear");
    assert_eq!(queue.changes_at(NOW), Some(NOW + CLEAR));

    // An answer that got lost must not hide its item for good. Nobody may press a key by then,
    // so the loop has to know when to draw it again.
    let mut after = cx(WIDE);
    after.now += HIDE;
    assert!(queue.lines(&all, &after).iter().any(|line| line.asks));
    assert_eq!(queue.changes_at(NOW + CLEAR), Some(after.now));
    assert_eq!(queue.changes_at(after.now), None);
}

// [queue.next]
#[test]
fn all_clear_stands_for_a_moment_after_the_last_answer_from_here() {
    let mut all = home([keys()]);
    all.sessions = sample::busy().sessions;
    let working = |count| {
        let mut home = all.clone();
        let states = (0..).map(|n| match n < count {
            true => SessionState::Working,
            false => SessionState::Done,
        });
        for (session, state) in home.sessions.iter_mut().zip(states) {
            session.state = state;
        }
        home
    };
    let mut queue = entered(&all);
    let rows = queue.lines(&all, &cx(WIDE)).len();
    assert!(matches!(
        press(&mut queue, &all, &[Code::Enter]),
        Did::And(Then::Ask(_))
    ));
    let clear = [
        (0, "✓ All clear"),
        (1, "✓ All clear · 1 session working"),
        (4, "✓ All clear · 4 sessions working"),
    ];
    for (count, words) in clear {
        assert_eq!(heading(&queue, &working(count), WIDE), words);
    }
    let at = |seconds| Cx {
        now: NOW + seconds,
        ..cx(WIDE)
    };
    // The daemon takes the item away meanwhile.
    let empty = home([]);
    queue.changed(&empty, &at(0));
    for seconds in [0, 1] {
        let left = queue.lines(&empty, &at(seconds));
        assert_eq!(left.len(), rows, "what stands below stays where it is");
        assert!(left.iter().all(|line| line.text().trim().is_empty()));
    }
    // The clock of the machine can be set back, too.
    for at in [at(CLEAR), Cx { now: 1, ..at(0) }] {
        assert!(queue.lines(&empty, &at).is_empty());
        assert!(queue.head(&empty, &at).is_none());
    }

    // Another request has the heading at once.
    let other = home([store()]);
    queue.changed(&other, &at(0));
    assert!(heading(&queue, &other, WIDE).starts_with("! Needs you · 1"));

    // Someone answers in the pane, or the daemon refuses.
    let mut queue = entered(&all);
    queue.changed(&empty, &at(0));
    assert!(queue.head(&empty, &at(0)).is_none());
    let mut queue = entered(&all);
    press(&mut queue, &all, &[Code::Enter]);
    let refused = HomeReply::Refused {
        why: Refusal::Gone,
        say: "It's gone.".into(),
    };
    let request = HomeRequest::Answer {
        need: "keys".into(),
        seen: all.needs[0].seen.clone(),
        given: Given::One("allow_once".into()),
    };
    queue.reply_to(&request, refused, &empty, &at(0));
    assert!(queue.head(&empty, &at(0)).is_none());
}

#[test]
fn a_person_can_answer_in_their_own_words() {
    let home = home([name()]);
    let mut queue = entered(&home);
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    press(
        &mut queue,
        &home,
        &"Usage".chars().map(Code::Char).collect::<Vec<_>>(),
    );
    let drawn = "\
>? Name the new page |Cdx · 4m
   What should the page be called?
_  Usage
    Later    Open";
    assert_eq!(draw(&queue, &home, WIDE), drawn);
    let sent = answer("name", Given::Text("Usage".into()));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), sent);
}

#[test]
fn other_opens_a_field_for_the_answer() {
    let home = home([store()]);
    let to_other = [Code::Right, Code::Right];
    let mut queue = entered(&home);
    press(&mut queue, &home, &to_other);
    // Enter opens the field, and so does the first letter.
    let mut typed = entered(&home);
    press(&mut typed, &home, &to_other);
    press(&mut typed, &home, &[Code::Char('S')]);
    press(&mut queue, &home, &[Code::Enter]);
    assert_eq!(queue.paste("S", &home, &cx(WIDE)), Did::Done);
    let mut restored = Queue::default();
    restored.restore(queue.save());
    restored.changed(&home, &cx(WIDE));
    for mut queue in [queue, typed, restored] {
        press(&mut queue, &home, &[Code::Char('Q'), Code::Char('L')]);
        assert!(draw(&queue, &home, WIDE).ends_with("[Other…]   Send    Later    Open\n_  SQL"));
        let sent = answer("store", Given::Text("SQL".into()));
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), sent);
    }
}

// [queue.next] [queue.person-answers] Returning to a draft must not turn
// Enter into acceptance of the first suggestion or take the text cursor.
#[test]
fn returning_to_other_opens_the_draft_before_sending() {
    let home = home([store(), keys()]);
    let mut queue = entered(&home);
    assert_eq!(tap(&mut queue, &home, "Other…"), Did::Done);
    assert_eq!(queue.paste("SQLite", &home, &cx(WIDE)), Did::Done);
    assert_eq!(tap(&mut queue, &home, "Rotate the signing keys"), Did::Done);
    assert_eq!(
        tap(&mut queue, &home, "Reject"),
        answer("keys", Given::One("reject_once".into()))
    );

    assert_eq!(press(&mut queue, &home, &[Code::Char('x')]), Did::Pass);
    assert_eq!(queue.paste("elsewhere", &home, &cx(WIDE)), Did::Pass);
    assert!(foot(&queue, &home, WIDE).ends_with("↵ write"));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert!(draw(&queue, &home, WIDE).contains("_  SQLite"));
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        answer("store", Given::Text("SQLite".into()))
    );
}

// [queue.person-answers] Only an explicit choice can replace the draft.
#[test]
fn returning_to_other_keeps_the_named_answers_available() {
    let home = home([store(), keys()]);
    let mut queue = entered(&home);
    tap(&mut queue, &home, "Other…");
    queue.paste("SQLite", &home, &cx(WIDE));
    tap(&mut queue, &home, "Rotate the signing keys");
    tap(&mut queue, &home, "Add rate limits");
    assert!(draw(&queue, &home, WIDE).contains("[Other…]"));
    assert_eq!(
        press(&mut queue, &home, &[Code::Left, Code::Enter]),
        answer("store", Given::One("1".into()))
    );
}

// [queue.first] A tap on Later has no draft to return to.
#[test]
fn putting_off_a_question_leaves_its_first_answer_selected() {
    let home = home([store(), keys()]);
    let mut queue = entered(&home);
    tap(&mut queue, &home, "Later");
    assert_eq!(tap(&mut queue, &home, "Add rate limits"), Did::Done);
    assert!(draw(&queue, &home, WIDE).contains("[Redis]"));
}

#[test]
fn a_tap_takes_the_highlight_to_what_it_hit() {
    let home = home([keys(), store(), login()]);
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Down]);
    assert!(draw(&queue, &home, WIDE).contains(">? Add rate limits"));
    assert_eq!(tap(&mut queue, &home, "Rotate the signing keys"), Did::Done);
    assert!(first_row(&queue, &home).starts_with('>'));
    tap_head(&mut queue, &home);
    assert!(!queue.open(), "all of them are in view already");

    tap(&mut queue, &home, "Add rate limits");
    assert!(draw(&queue, &home, WIDE).contains(">? Add rate limits"));
    // This opens the field, and nothing goes out.
    assert_eq!(tap(&mut queue, &home, "Other…"), Did::Done);
    assert!(draw(&queue, &home, WIDE).contains("\n_"));
    let postgres = answer("store", Given::One("1".into()));
    assert_eq!(tap(&mut queue, &home, "Postgres"), postgres);
    let open = ask(HomeRequest::Open {
        session: "login-session".into(),
        from: None,
        need: Some("login".into()),
    });
    assert_eq!(tap(&mut queue, &home, "Open"), open);
}

#[test]
fn several_answers_are_ticked_and_go_together() {
    let reply = Reply::Several {
        answers: answers(&[("0", "Docs"), ("1", "Tests"), ("dismiss", "Dismiss")]),
    };
    let home = home([need("many", "Clean up", "What should go?", reply)]);
    let mut queue = entered(&home);
    let send = [Code::Right, Code::Right, Code::Right, Code::Enter];
    let nothing = say("Choose at least one answer.");
    assert_eq!(press(&mut queue, &home, &send), nothing);
    press(&mut queue, &home, &[Code::Left, Code::Left, Code::Enter]);
    let ticked = " · Docs   [✓ Tests]   Dismiss    Send    Later    Open";
    assert!(draw(&queue, &home, WIDE).contains(ticked));
    press(&mut queue, &home, &[Code::Left, Code::Enter]);
    let both = answer("many", Given::Several(vec!["0".into(), "1".into()]));
    assert_eq!(press(&mut queue, &home, &send), both);

    let mut queue = entered(&home);
    let dismiss = answer("many", Given::One("dismiss".into()));
    let keys = [Code::Right, Code::Right, Code::Enter];
    assert_eq!(press(&mut queue, &home, &keys), dismiss);
}

#[test]
fn ticks_go_together_with_the_persons_own_words() {
    let reply = Reply::Several {
        answers: answers(&[("0", "Unit tests"), ("1", "Lint"), ("other", "Other…")]),
    };
    let home = home([need("checks", "Merge", "What should run?", reply), keys()]);
    let own = [Code::Enter, Code::Right, Code::Right, Code::Char('A')];
    let both = answer("checks", Given::Text("Unit tests\nA".into()));
    let mut queue = entered(&home);
    press(&mut queue, &home, &own);
    let mut restored = Queue::default();
    restored.restore(queue.save());
    restored.changed(&home, &cx(WIDE));
    for mut queue in [queue, restored] {
        assert!(draw(&queue, &home, WIDE).contains("✓ Unit tests    · Lint   [Other…]"));
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), both);
    }

    // "Send" is about everything on the screen too.
    let mut queue = entered(&home);
    press(&mut queue, &home, &own);
    press(&mut queue, &home, &[Code::Tab]);
    let drawn = " ✓ Unit tests    · Lint    Other…   [Send]   Later    Open\n   A";
    assert!(draw(&queue, &home, WIDE).contains(drawn));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), both);

    // Up leads from the field to the answers above it, and then away. Nothing gets lost.
    let mut queue = entered(&home);
    press(&mut queue, &home, &own);
    assert_eq!(press(&mut queue, &home, &[Code::Up]), Did::Done);
    assert!(draw(&queue, &home, WIDE).contains("[Other…]   Send    Later    Open\n   A"));
    assert_eq!(press(&mut queue, &home, &[Code::Up]), Did::Pass);
    queue.leave();
    let drawn = "[✓ Unit tests]   · Lint    Other…    Send    Later    Open\n   A";
    assert!(draw(&queue, &home, WIDE).contains(drawn));
}

// [queue.show-all]
#[test]
fn enter_opens_the_reader_without_a_choice_and_sends_only_from_the_choices() {
    let mut long = keys();
    let lines: Vec<_> = (0..60).map(|n| format!("+ line {n}")).collect();
    long.detail = Some(lines.join("\n"));
    let home = home([long, store()]);
    let mut queue = entered(&home);
    let start = "\
>! Rotate the signing keys |Cdx · 4m
   Run ./scripts/rotate-keys.sh --env staging --dry-run
   + line 0
   + line 1
   + line 2
   + line 3
    Top  Prev  Next  End  1-5/61
    Allow once    Reject    Later    Open
 ? Add rate limits · Which store should hold the counters? |Cdx · 4m";
    assert_eq!(draw(&queue, &home, WIDE), start);

    press(&mut queue, &home, &[Code::Enter]);
    assert!(queue.open());
    let allow = answer("keys", Given::One("allow_once".into()));
    for at in [0, 18, 36, 54] {
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
        assert!(!draw(&queue, &home, WIDE).contains('['), "nothing to press");
        let foot = foot(&queue, &home, WIDE);
        assert!(
            foot.contains("61 lines") && foot.contains("Esc back"),
            "{foot}"
        );
        assert!(matches!(queue.page, Some(PageFocus::Row(row, _)) if row == at));
        press(&mut queue, &home, &[Code::Down]);
    }
    assert!(draw(&queue, &home, WIDE).contains("[Allow once]"));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), allow);
}

/// Every key that the parser knows, with every combination of Shift, Alt, and Ctrl, in the
/// old and in the new form.
fn every_key() -> HashSet<Key> {
    let mut sent = Vec::new();
    for mods in 1..=8 {
        let codes = (0..128).chain(57_344..57_440);
        sent.extend(codes.map(|code| format!("\x1b[{code};{mods}u")));
        sent.extend((1..40).map(|n| format!("\x1b[{n};{mods}~")));
        sent.extend(('A'..='Z').map(|last| format!("\x1b[1;{mods}{last}")));
    }
    let bytes = (0..128_u8).map(char::from);
    sent.extend(bytes.flat_map(|byte| [byte.to_string(), format!("\x1b{byte}")]));
    let keys = sent.iter().flat_map(|bytes| {
        let (mut parser, mut inputs) = (Parser::default(), Vec::new());
        parser.feed(bytes.as_bytes(), &mut inputs);
        parser.settle(&mut inputs);
        inputs
    });
    let keys = keys.filter_map(|input| match input {
        Input::Key(key) => Some(key),
        _ => None,
    });
    let keys: HashSet<_> = keys.collect();
    let enters = keys.iter().filter(|key| key.code == Code::Enter);
    assert_eq!((enters.count(), keys.len() > 700), (8, true));
    keys
}

// The loop holds back an Enter that comes too early, and no other key.
// [queue.person-answers]
#[test]
fn no_key_but_enter_sends_an_answer() {
    let long = Need {
        text: "./step\n".repeat(30),
        ..keys()
    };
    let several = Reply::Several {
        answers: answers(&[("0", "Docs"), ("1", "Tests")]),
    };
    let several = need("many", "Clean up", "What should go?", several);
    let states = [
        (keys(), vec![]),
        (name(), vec![Code::Char('A')]),
        (several, vec![Code::Enter, Code::Right, Code::Right]),
        (long, vec![Code::Enter, Code::Down, Code::Down]),
    ];
    let states = states.map(|(need, before)| (home([need]), before));
    for key in every_key() {
        for (home, before) in &states {
            let mut queue = entered(home);
            press(&mut queue, home, before);
            let did = queue.key(key, home, &cx(WIDE));
            let sends = matches!(did, Did::And(Then::Ask(HomeRequest::Answer { .. })));
            assert_eq!(sends, key == Key::plain(Code::Enter), "{key:?}: {did:?}");
        }
    }
}

// [queue.first]
#[test]
fn a_wide_pane_has_a_row_for_as_many_items_as_fit() {
    let page = |n| {
        need(
            &format!("n{n}"),
            &format!("Page {n}"),
            "Keep it?",
            Reply::Text,
        )
    };
    let home = home(std::iter::once(keys()).chain((1..9).map(page)));
    let queue = entered(&home);
    let in_rows = |rows| drawn(queue.lines(&home, &column(rows)));
    let some = "\
>! Rotate the signing keys |Cdx · 4m
   Run ./scripts/rotate-keys.sh --env staging --dry-run
   [Allow once]   Reject    Later    Open
 Up next · 8 |↑↓ switch · L later
 ? Page 1 · Keep it? |Cdx · 4m
 ? Page 2 · Keep it? |Cdx · 4m
 ? Page 3 · Keep it? |Cdx · 4m";
    assert_eq!(in_rows(2), some);
    assert_eq!(in_rows(7), some);
    assert_eq!(in_rows(8).lines().count(), 8);
    assert!(in_rows(40).ends_with("\n ? Page 8 · Keep it? |Cdx · 4m"));
}

#[test]
fn the_highlight_opens_each_item_on_its_way() {
    let mut home = home([keys(), store(), name(), login()]);
    let cx = cx(WIDE);
    let mut queue = entered(&home);
    let mut to = |code, home: &Home| {
        let did = press_in(&mut queue, home, &[code], &cx);
        (did, here(&queue, home, &cx))
    };
    let title = |words: &str| format!(">? {words} |Cdx · 4m");
    let limits = title("Add rate limits");
    assert_eq!(to(Code::Down, &home), (Did::Done, limits.clone()));
    let page = title("Name the new page");
    assert_eq!(to(Code::Down, &home), (Did::Done, page.clone()));
    let last = title("Compare two libraries");
    assert_eq!(to(Code::Down, &home), (Did::Done, last.clone()));
    assert_eq!(to(Code::Down, &home), (Did::Pass, last));
    assert_eq!(to(Code::Up, &home), (Did::Done, page.clone()));
    assert_eq!(to(Code::Up, &home), (Did::Done, limits));
    // What takes the place of an answered item has the highlight.
    let redis = answer("store", Given::One("0".into()));
    assert_eq!(to(Code::Enter, &home), (redis, page.clone()));

    // From below it comes to the last one in view.
    let mut queue = Queue::default();
    queue.enter(From::Below, &home, &cx);
    assert_eq!(here(&queue, &home, &cx), page);

    // Whatever comes before it, the item with the highlight stays in view.
    queue.enter(From::Above, &home, &cx);
    let new = (0..5).map(|n| need(&format!("n{n}"), "New", "May I?", Reply::Text));
    home.needs.splice(0..0, new);
    queue.changed(&home, &cx);
    let drawn = drawn(queue.lines(&home, &cx));
    let at = " ? New · May I? |Cdx · 4m\n>! Rotate the signing keys |Cdx · 4m\n";
    assert!(drawn.starts_with(at), "{drawn}");
    let next = "\n ? Add rate limits · Which store should hold the counters? |Cdx · 4m";
    assert!(drawn.ends_with(next), "{drawn}");
}

#[test]
fn each_item_keeps_the_words_that_were_written_for_it() {
    let second = Need {
        id: "second".into(),
        ..name()
    };
    let home = home([name(), second]);
    let cx = column(20);
    let mut queue = entered(&home);
    let empty = drawn(queue.lines(&home, &cx));
    assert!(
        empty.contains("\n_  Write an answer    Later    Open\n"),
        "{empty}"
    );
    let keys = [Code::Char('A'), Code::Down, Code::Char('B')];
    press_in(&mut queue, &home, &keys, &cx);
    let written = drawn(queue.lines(&home, &cx));
    assert!(written.ends_with("\n_  B\n    Later    Open"), "{written}");
    press_in(&mut queue, &home, &[Code::Up], &cx);
    let written = drawn(queue.lines(&home, &cx));
    assert!(written.contains("\n_  A\n    Later    Open\n"), "{written}");
    let lines = queue.lines(&home, &cx);
    tap_in(&mut queue, &home, &lines, "A", &cx);
    let sent = answer("name", Given::Text("CA".into()));
    let keys = [Code::Char('C'), Code::Enter];
    assert_eq!(press_in(&mut queue, &home, &keys, &cx), sent);
}

/// A script of twelve lines, with its reason and what led to it.
fn script() -> Home {
    let session = sample::busy().session("s0").unwrap().clone();
    let steps = [
        (MomentKind::Said, "I read how the keys are made."),
        (MomentKind::Read, "docs/keys.md"),
    ];
    let moments = steps.map(|(kind, text)| Moment {
        at: NOW,
        kind,
        open: false,
        text: text.into(),
        lines: Vec::new(),
        added: None,
        removed: None,
    });
    let host = |n: usize| format!("  ./deploy.sh host-{n}");
    let text: Vec<_> = (1..=11).map(host).collect();
    let mut home = home([Need {
        session: Some(session.id.clone()),
        text: format!("set -eu\n{}", text.join("\n")),
        detail: Some("Every host needs the new key.".into()),
        ..keys()
    }]);
    home.recent = vec![Recent {
        session: session.id.clone(),
        seq: 1,
        moments: moments.into(),
        more: false,
        turn: None,
    }];
    home.sessions = vec![session];
    home
}

fn dialog(message: &str) -> Home {
    let mut home = script();
    home.usage.outlook = Outlook::NotRead;
    home.sessions[0].state = SessionState::NeedsYou;
    home.needs[0].kind = NeedKind::CheckSession;
    home.needs[0].text = vapor_proto::CLIENT_DIALOG.into();
    home.needs[0].reply = Reply::Pane;
    home.needs[0].detail = None;
    let steps = &mut home.recent[0].moments;
    steps[0].kind = MomentKind::Update;
    steps[0].text = message.into();
    steps[1].kind = MomentKind::Ran;
    steps[1].text = "make test".into();
    home
}

// [queue.first] [queue.unsure] [screen.widths]
#[test]
fn notification_context_follows_the_request_and_keeps_the_last_line() {
    let message = format!(
        "{}\nLast result: all tests passed.",
        "Another build is running.\n".repeat(10)
    );
    let home = dialog(&message);
    let need = &home.needs[0];
    for width in [40, 60, 80] {
        for rows in [14, 40] {
            let lines = entered(&home).preview(&key(need), &home, &Cx { rows, ..cx(width) });
            let text = drawn(lines.clone());
            let first = text.find("Another build").unwrap();
            assert!(text.find("Later").unwrap() < first, "{text}");
            assert!(text.contains("Latest update"), "{text}");
            assert_eq!(text.matches("Another build").count(), 10, "{text}");
            assert_eq!(text.matches("Last result").count(), 1, "{text}");
            assert!(
                !text.contains("Possible question") && !text.contains('…'),
                "{text}"
            );
            assert!(
                lines
                    .iter()
                    .filter(|line| line.text().contains("build"))
                    .all(|line| !line.asks)
            );
            assert!(text.contains("make test"), "{text}");
        }
    }
}

// [queue.unsure] [queue.changed]
#[test]
fn notification_context_does_not_turn_an_earlier_turn_into_the_request() {
    let mut home = dialog("Which release should I use?");
    let name = key(&home.needs[0]);
    let steps = &mut home.recent[0].moments;
    steps[0].kind = MomentKind::Said;
    steps.push(Moment {
        kind: MomentKind::Asked,
        text: "Run the next test".into(),
        ..steps[0].clone()
    });
    let text = drawn(entered(&home).preview(&name, &home, &cx(WIDE)));
    assert!(
        !text.contains("Which release") && !text.contains("Possible question"),
        "{text}"
    );
    assert!(text.contains("Open") && text.contains("Later"));
}

// [queue.unsure] [queue.person-answers]
#[test]
fn notification_context_can_point_out_a_decision_but_cannot_offer_an_answer() {
    let question = "Should I continue with the first option?";
    let message = format!("{}\n{question}", "The tests passed.\n".repeat(12));
    let mut home = dialog(&message);
    let name = key(&home.needs[0]);
    let preview = |home: &Home| drawn(entered(home).preview(&name, home, &cx(60)));
    let text = preview(&home);
    assert!(
        text.find("Possible question")
            .is_some_and(|p| p < text.find("The tests passed.").unwrap()),
        "{text}"
    );
    assert_eq!(text.matches(question).count(), 1, "{text}");
    assert!(text.contains("Open") && text.contains("Read message") && !text.contains("Allow once"));
    // The preview in a short window must show the question with its heading.
    let mut screen = at_the_queue(
        (219, 14),
        FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))),
    );
    assert!(
        place(screen.frame(), question).is_some(),
        "{:?}",
        on_screen(screen.frame())
    );
    for quoted in [
        format!("> {question}"),
        format!("    {question}"),
        format!("```\n{question}\n```"),
    ] {
        home.recent[0].moments[0].text = quoted;
        assert!(!preview(&home).contains("Possible question"));
    }
    home.recent[0].moments[0].text = format!("{question}\n> {question}");
    assert!(preview(&home).contains(&format!("│ {question}")));
    home.recent[0].moments[0].text = message;
    home.needs[0].text = vapor_proto::CLIENT_QUESTION.into();
    assert!(preview(&home).contains("Possible question"));
    // [queue.unsure] A menu can be a model picker. A question in
    // the last update does not identify what the menu is for.
    home.needs[0].text = vapor_proto::CLIENT_CHOICES.into();
    let menu = preview(&home);
    assert!(
        menu.contains("review the choices") && menu.contains("Read message"),
        "{menu}"
    );
    assert!(
        !menu.contains("Possible question") && !menu.contains("Allow once"),
        "{menu}"
    );
    home.needs[0].text = "Run the checks again?".into();
    assert!(!preview(&home).contains("Possible question"));
    let mut older = home.recent[0].moments[0].clone();
    older.kind = MomentKind::Said;
    older.text = question.into();
    home.recent[0].moments.insert(0, older);
    home.recent[0].moments[1].text = "Work continues.".into();
    home.needs[0].reply = keys().reply;
    let verified = preview(&home);
    assert!(verified.contains("Run the checks again?") && !verified.contains("Possible question"));
}

// [queue.unsure] Losing an approval menu does not turn an earlier
// question in the transcript into the reason the session needs attention.
#[test]
fn notification_context_keeps_a_suspended_permission_separate_from_a_question() {
    let question = "Should I continue with the first option?";
    let mut home = dialog(question);
    home.needs[0].seen = "permission-instance-1".into();
    let need = &home.needs[0];
    let moment = &home.recent[0].moments[0];
    assert_eq!(message(need, moment), [("Latest update", question)]);
    let text = drawn(entered(&home).preview(&key(need), &home, &cx(60)));
    assert!(
        text.contains("Read message") && text.contains("Latest update"),
        "{text}"
    );
    assert!(
        !text.contains("Possible question") && !text.contains("Allow once"),
        "{text}"
    );
}

// [queue.person-answers] [queue.changed] [sessions.open]
#[test]
fn notification_context_returns_to_the_same_request_without_selecting_an_answer() {
    let mut home = dialog(&format!("{}…", "x".repeat(Recent::PREVIEW)));
    home.needs[0].text = "First request".into();
    home.needs.push(Need {
        id: "other".into(),
        text: "Second request".into(),
        reply: keys().reply,
        ..home.needs[0].clone()
    });
    for back in [
        pressed(Code::Esc),
        Input::Key(Key {
            ctrl: true,
            ..Key::plain(Code::Char('g'))
        }),
    ] {
        let mut screen = at_the_queue(
            (80, 30),
            FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))),
        );
        let (col, row) = place(screen.frame(), "Second request").unwrap();
        screen.input(Input::Tap { col, row }, 3_000);
        let (col, row) = place(screen.frame(), "Read message").unwrap();
        screen.input(Input::Tap { col, row }, 4_000);
        assert!(
            place(screen.frame(), "Second request").is_some(),
            "{:?}",
            on_screen(screen.frame())
        );
        assert!(place(screen.frame(), "First request").is_none());
        assert!(screen.reading_session().is_some());
        screen.input(back, 5_000);
        assert!(place(screen.frame(), "Allow once").is_some());
        assert_eq!(screen.reading_session(), None);
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 6_000), NONE);
    }
}

// [queue.unsure] [sessions.open] [screen.tap] [screen.widths]
#[test]
fn notification_context_opens_the_reader_without_answering() {
    for cols in [40, 60, 80, 120, 219] {
        let home = dialog("The tests are running.");
        let id = home.sessions[0].id.clone();
        let mut screen = at_the_queue(
            (cols, 24),
            FromDaemon::Event(HomeEvent::All(Box::new(home))),
        );
        let (col, row) = place(screen.frame(), "Read message")
            .unwrap_or_else(|| panic!("{cols}: {:?}", on_screen(screen.frame())));
        screen.input(Input::Tap { col, row }, 3_000);
        screen.frame();
        assert_eq!(screen.reading_session(), Some(id.as_str()), "{cols}");
        let sent = asked(&mut screen);
        assert!(sent.iter().any(|r| matches!(r, HomeRequest::Look { sessions, detail: true, .. } if sessions.first() == Some(&id))), "{cols}: {sent:?}");
        assert!(
            !sent
                .iter()
                .any(|r| matches!(r, HomeRequest::Answer { .. } | HomeRequest::Open { .. }))
        );
        screen.input(pressed(Code::Esc), 4_000);
        assert!(place(screen.frame(), "Read message").is_some(), "{cols}");
        assert_eq!(screen.reading_session(), None);
    }
}

// [queue.unsure] Hints and delivery status can arrive without a replacement
// prompt or any change in the transcript.
#[test]
fn notification_context_refreshes_the_same_request_as_the_client_reports_more() {
    let mut home = dialog("The tests finished.");
    let change = |home: &Home| {
        FromDaemon::Event(HomeEvent::Change(Box::new(vapor_proto::home::HomeChange {
            version: home.version,
            needs: Some(home.needs.clone()),
            ..Default::default()
        })))
    };
    home.needs[0].text = "Choose a build.".into();
    home.needs[0].detail = Some("Waiting for controls.".into());
    let mut screen = at_the_queue(
        (60, 24),
        FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))),
    );
    let (col, row) = place(screen.frame(), "Read message").unwrap();
    screen.input(Input::Tap { col, row }, 3_000);
    assert!(place(screen.frame(), "Waiting for controls.").is_some());
    home.version += 1;
    home.needs[0].detail = Some("Possible question · Debug or release?".into());
    screen.daemon(change(&home), 4_000);
    assert!(place(screen.frame(), "Possible question · Debug or release?").is_some());
    home.version += 1;
    home.needs[0].text = "Confirming your answer.".into();
    screen.daemon(change(&home), 5_000);
    assert!(place(screen.frame(), "Confirming your answer.").is_some());
    assert!(place(screen.frame(), "Choose a build.").is_none());
}

// [sessions.open] [screen.widths] The first feed carries a preview.
// Selecting the reader asks for the whole update, even on a narrow screen.
#[test]
fn notification_context_follows_a_full_update_to_its_last_line() {
    let text = format!("{}Final result", "The tests passed.\n".repeat(300));
    let mut home = dialog(&text);
    let mut full = home.recent[0].clone();
    home.recent[0].keep_preview();
    let preview = drawn(entered(&home).preview(&key(&home.needs[0]), &home, &cx(60)));
    assert!(
        preview.contains("Read message") && !preview.contains('…'),
        "{preview}"
    );
    let version = home.version + 1;
    let mut screen = at_the_queue((40, 20), FromDaemon::Event(HomeEvent::All(Box::new(home))));
    let (col, row) = place(screen.frame(), "Read message").unwrap();
    screen.input(Input::Tap { col, row }, 3_000);
    assert!(!on_screen(screen.frame()).contains("passed."));
    let _ = asked(&mut screen);
    full.seq += 1;
    let change = vapor_proto::home::HomeChange {
        version,
        recent: vec![full],
        ..Default::default()
    };
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(change))),
        4_000,
    );
    screen.frame();
    for cols in [40, 60, 80, 219] {
        screen.resize(cols, 24);
        screen.frame();
        let col = crate::columns::Columns::of(cols).conversation().left + 4;
        screen.input(
            Input::Wheel {
                by: 1000,
                col,
                row: 5,
            },
            5_000 + u64::from(cols),
        );
        assert!(
            place(screen.frame(), "Final result").is_some(),
            "{cols}: {:?}",
            on_screen(screen.frame())
        );
    }
}

// [queue.changed] [screen.tap] [sessions.open]
#[test]
fn notification_context_can_be_read_to_the_end_before_a_replacement_arrives() {
    let mut home = dialog(&format!(
        "{}\nLast result",
        "The tests passed.\n".repeat(65)
    ));
    let event = |h: &Home| FromDaemon::Event(HomeEvent::All(Box::new(h.clone())));
    let mut screen = at_the_queue((219, 30), event(&home));
    let (col, row) = place(screen.frame(), "Read message").unwrap();
    assert!(place(screen.frame(), "Last result").is_none());
    let wheel = {
        let (col, row) = place(screen.frame(), "The tests passed.").unwrap();
        move |by| Input::Wheel { by, col, row }
    };
    screen.input(wheel(100), 3_000);
    assert!(
        place(screen.frame(), "Last result").is_some(),
        "{:?}",
        on_screen(screen.frame())
    );
    screen.input(wheel(-100), 3_500);
    screen.frame();
    screen.input(pressed(Code::Right), 4_000);
    screen.frame();
    screen.input(pressed(Code::Enter), 5_000);
    screen.frame();
    assert!(screen.reading_session().is_some());
    home.needs[0].seen = "new".into();
    home.needs[0].text = "Continue with the next build?".into();
    home.needs[0].reply = keys().reply;
    home.version += 1;
    screen.daemon(event(&home), 6_000);
    assert!(place(screen.frame(), "This request changed or ended.").is_some());
    screen.input(pressed(Code::Esc), 7_000);
    screen.frame();
    assert_eq!(screen.reading_session(), None);
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 7_001), NONE);
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 8_000), NONE);
}

#[test]
fn a_waiting_command_leaves_the_last_read_in_the_queue_preview() {
    let mut home = script();
    home.sessions[0].state = SessionState::NeedsYou;
    home.needs[0].detail = None;
    let name = key(&home.needs[0]);
    let steps = &mut home.recent[0].moments;
    steps.push(Moment {
        kind: MomentKind::Ran,
        text: "make deploy".into(),
        open: true,
        ..steps[1].clone()
    });
    for width in [40, 60, 80] {
        let cx = Cx {
            rows: 60,
            ..cx(width)
        };
        let shown = drawn(entered(&home).preview(&name, &home, &cx));
        assert!(shown.contains("I read how the keys are made."), "{shown}");
        assert!(shown.contains("docs/keys.md"), "{shown}");
        assert!(!shown.contains("make deploy"), "{shown}");
    }
}

#[test]
fn what_led_to_a_request_leaves_room_for_older_moments() {
    let mut home = script();
    let name = key(&home.needs[0]);
    let rows = |home: &Home| {
        let cx = Cx { rows: 40, ..cx(60) };
        entered(home).preview(&name, home, &cx).len()
    };
    assert!(rows(&home) < 40);
    home.recent[0].more = true;
    assert_eq!(rows(&home), 40);
}

// [queue.show-all]
#[test]
fn a_long_request_stands_beside_its_answers() {
    let home = script();
    let need = &home.needs[0];
    let queue = entered(&home);
    let lines = queue.lines(&home, &column(40));
    let short = "\
>! Rotate the signing keys |Cdx · 4m
   set -eu
     ./deploy.sh host-1
   11 more lines
   [Allow once]   Reject    Later    Open";
    assert_eq!(drawn(lines.clone()), short);
    // The loop holds back Enter and the answers until the preview has shown the rest.
    let more: Vec<_> = lines.iter().map(|line| line.more).collect();
    assert_eq!(more, [false, false, false, true, false]);
    let row = lines[4].tap.as_ref();
    assert_eq!(row, lines[1].tap.as_ref(), "a tap beside the answers");

    let (width, rows) = column(40).beside.unwrap();
    let small = |rows| Cx { rows, ..cx(width) };
    let lines = queue.preview(&key(need), &home, &small(rows));
    assert!(lines.iter().all(|line| line.key == key(need)));
    for words in ["Every", "set -eu", "host-1", "host-11"] {
        let line = lines.iter().find(|line| line.text().contains(words));
        assert!(line.unwrap().asks, "{words}");
    }
    let whole = drawn(lines);
    assert!(!whole.contains(&need.from), "its heading has the title");
    let mut blocks = whole.split("\n\n");
    assert!(blocks.next().unwrap().contains("Opus high"));
    assert_eq!(blocks.next(), Some("   Every host needs the new key."));
    let hosts = (1..=11).map(|n| format!("!    ./deploy.sh host-{n}\n"));
    let request = format!("!\n!  set -eu\n{}!", hosts.collect::<String>());
    assert_eq!(blocks.next(), Some(request.as_str()));
    let answers = "    Allow once    Reject    Later    Open";
    assert_eq!(blocks.next(), Some(answers));
    let before = blocks.collect::<String>();
    assert!(before.contains("I read how") && before.contains("docs/keys.md"));
    // The loop has to know whose steps these are, because the daemon sends them only when asked.
    let session = need.session.clone().unwrap();
    assert_eq!(queue.looks_at(&key(need), &home), [session]);
    assert!(queue.looks_at("other 1", &home).is_empty());

    // When the preview is too short, the request scrolls in the list.
    // The agent's latest message can arrive after the request.
    let last = "\n\n   Latest message\n   I read how the keys are made.";
    let mut home = home;
    home.needs[0].detail = None;
    let need = &home.needs[0];
    let mut fits = 0;
    for rows in 10..40 {
        let low = Cx {
            beside: Some((width, rows)),
            ..column(40)
        };
        let list = drawn(queue.lines(&home, &low));
        let whole = queue.preview(&key(need), &home, &small(rows));
        let buttons = whole
            .iter()
            .position(|line| line.text().contains("Later"))
            .unwrap();
        let whole = drawn(whole);
        assert!(whole.contains("host-11"));
        if whole.contains("Allow once") {
            fits += 1;
            assert!(buttons < usize::from(rows), "{rows}: {whole}");
            assert!(list.ends_with("10 more lines\n   [Allow once]   Reject    Later    Open"));
        } else {
            assert_eq!(fits, 0);
            assert!(whole.contains("\n    Later    Open"));
            assert!(list.ends_with(" host-4\n    Top  Prev  Next  End  1-5/12\n    Allow once    Reject    Later    Open"), "{list}");
        }
        assert!(
            whole.contains(last) && whole.find("Later") < whole.find(last),
            "{rows}: {whole}"
        );
    }
    assert!(fits > 2);
}

#[test]
fn no_word_of_a_title_gets_lost_between_its_rows() {
    let from = "Add rate limits to the public API and to every page behind it";
    for until in [None, Some(NOW + 50), Some(NOW + 3_000)] {
        let home = home([Need {
            from: from.into(),
            until,
            ..store()
        }]);
        let queue = entered(&home);
        for width in 24..WIDE {
            let lines = queue.lines(&home, &cx(width));
            let cells = |pieces: &[Piece]| pieces.iter().map(Piece::width).sum::<usize>();
            let first = cells(&lines[0].left) + 2 + cells(&lines[0].right);
            assert!(
                first <= usize::from(width + INDENT),
                "the loop cuts {width}"
            );
            let pieces = lines.iter().take(2).flat_map(|line| &line.left);
            let titles = pieces.filter_map(|piece| match piece {
                Piece::Text { text, tone, .. } if *tone == Tone::Title => Some(text.trim()),
                _ => None,
            });
            let title = titles.collect::<Vec<_>>().join(" ");
            assert!(
                from.starts_with(title.trim_end_matches('…')),
                "{width}: {title}"
            );
        }
    }
}

// [screen.widths]
#[test]
fn a_client_is_shown_by_its_mark_where_the_terminal_draws_pictures() {
    let home = home([name(), keys()]);
    let shows = |pictures| {
        let cx = Cx {
            pictures,
            ..cx(WIDE)
        };
        let rows = Queue::default().lines(&home, &cx);
        let marks = rows.iter().flat_map(|row| &row.right);
        marks
            .filter(|piece| matches!(piece, Piece::Mark(_)))
            .count()
    };
    assert_eq!((shows(false), shows(true)), (0, 2));
}

#[test]
fn a_row_names_a_login_once_and_keeps_every_word_of_a_command() {
    let full = Need {
        client: None,
        session: None,
        ..need(
            "full",
            "Claude B",
            "Claude B is paused. Resume this login?",
            Reply::Pane,
        )
    };
    let runs = need("runs", "Run", "Run cargo test", Reply::Pane);
    let home = home([name(), full, runs]);
    let rows = draw(&Queue::default(), &home, WIDE);
    assert!(rows.contains(" Claude B · is paused."), "{rows}");
    assert!(rows.contains(" Run · Run cargo test"), "{rows}");
}

#[test]
fn a_title_that_the_queue_cuts_is_read_in_the_preview() {
    let mut home = script();
    home.needs[0].from = "Rotate the signing keys on every host that uses the old ones, \
        tell the teams that sign with them, and remove the old keys from the vault afterwards, \
        together with every copy of them"
        .into();
    let queue = entered(&home);
    let cx = column(40);
    let list = drawn(queue.lines(&home, &cx));
    assert_eq!(list.lines().nth(1), Some("   set -eu"));
    let (width, rows) = cx.beside.unwrap();
    let at = |now| Cx {
        rows,
        now,
        ..self::cx(width)
    };
    let name = key(&home.needs[0]);
    let head = |now| {
        let head = queue.preview_head(&name, &home, &at(now)).unwrap();
        drawn(head.rows(width, false, false))
    };
    let title = " ! Rotate the signing keys on every host that uses the… |4m";
    assert_eq!(head(NOW), title);
    let lines = queue.preview(&name, &home, &at(NOW));
    let title = "   Rotate the signing keys on every host that uses the old
   ones, tell the teams that sign with them, and remove the old
   keys from the vault afterwards, together with every copy of
   them
";
    assert!(drawn(lines.clone()).starts_with(title));
    // Someone who answers has seen all of it, and a longer wait moves none of it.
    assert!(lines[..4].iter().all(|line| line.asks));
    let later = queue.preview(&name, &home, &at(NOW + 40_000_000));
    let left = lines[..4].iter().map(|line| &line.left);
    assert!(left.eq(later[..4].iter().map(|line| &line.left)));
}

#[test]
fn the_preview_answers_the_item_that_it_shows() {
    let home = home([keys(), store(), name()]);
    let cx = column(40);
    let mut queue = entered(&home);
    let shows = |queue: &Queue, need: &Need| {
        let (width, rows) = cx.beside.unwrap();
        // The name of an older version still leads to the item.
        queue.preview(
            &format!("{} 0 2", need.id),
            &home,
            &Cx {
                rows,
                ..self::cx(width)
            },
        )
    };
    let lines = shows(&queue, &home.needs[1]);
    let postgres = answer("store", Given::One("1".into()));
    assert_eq!(tap_in(&mut queue, &home, &lines, "Postgres", &cx), postgres);
    assert!(shows(&queue, &home.needs[1]).is_empty(), "it is answered");

    let lines = shows(&queue, &home.needs[2]);
    tap_in(&mut queue, &home, &lines, "Write an answer", &cx);
    press_in(&mut queue, &home, &[Code::Char('A')], &cx);
    let list = drawn(queue.lines(&home, &cx));
    assert!(list.ends_with("\n_  A\n    Later    Open"), "{list}");
    // Nothing moves in the preview while the person types.
    assert_eq!(shows(&queue, &home.needs[2]), lines);
    assert!(queue.preview("rest", &home, &cx).is_empty());
}

#[test]
fn a_long_command_breaks_before_what_runs_next() {
    let request = |need: &Need, width| -> Vec<String> {
        let rows = super::request(need, width).into_iter();
        rows.map(|(row, _)| Line::new("", vec![row]).text())
            .collect()
    };
    let check = "./scripts/check.sh --env staging";
    let mut need = keys();
    need.text = format!("  cargo test --workspace -- --nocapture && {check} | tee out.log");
    let broken = [
        "  cargo test --workspace --",
        "      --nocapture",
        "      && ./scripts/check.sh --env",
        "          staging",
        "      | tee out.log",
    ];
    assert_eq!(request(&need, 36), broken);
    assert_eq!(request(&need, 200), [need.text.as_str()]);
    // Somebody's words stay as they are.
    need.kind = NeedKind::Question;
    need.text = "Shall I run the tests && deploy?".into();
    assert_eq!(request(&need, 26), ["Shall I run the tests &&", "deploy?"]);
}

// [queue.next]
#[test]
fn later_puts_an_item_last_at_once() {
    let home = home([keys(), store()]);
    let mut queue = entered(&home);
    let later = |id: &str| ask(HomeRequest::Later { need: id.into() });
    let keys = [Code::Right, Code::Right, Code::Enter];
    assert_eq!(press(&mut queue, &home, &keys), later("keys"));
    assert!(first_row(&queue, &home).starts_with(">? Add rate limits"));
    assert!(draw(&queue, &home, WIDE).contains("\n ! Rotate the signing keys · Run"));
    let keys = [Code::Right, Code::Right, Code::Right, Code::Enter];
    assert_eq!(press(&mut queue, &home, &keys), later("store"));
    assert!(first_row(&queue, &home).starts_with(">! Rotate the signing keys"));
    // After the last one, the others begin again.
    press(&mut queue, &home, &[Code::Down, Code::Char('l')]);
    assert!(first_row(&queue, &home).starts_with(">! Rotate the signing keys"));
}

// [queue.next]
#[test]
fn what_another_screen_puts_off_comes_last_here_too() {
    let order = |needs: [Need; 3]| home(needs);
    let ids = |queue: &Queue, home: &Home| -> Vec<String> {
        let items = queue.items(home, &cx(WIDE)).into_iter();
        items.map(|need| need.id.clone()).collect()
    };
    let before = order([keys(), store(), name()]);
    let mut queue = entered(&before);
    press(&mut queue, &before, &[Code::Char('l')]);
    // The next feed can come before the daemon has heard of it.
    queue.changed(&before, &cx(WIDE));
    assert_eq!(ids(&queue, &before), ["store", "name", "keys"]);
    let heard = order([store(), name(), keys()]);
    queue.changed(&heard, &cx(WIDE));
    assert_eq!(ids(&queue, &heard), ["store", "name", "keys"]);
    let other = order([name(), keys(), store()]);
    queue.changed(&other, &cx(WIDE));
    assert_eq!(ids(&queue, &other), ["name", "keys", "store"]);
}

// [approvals.person] [queue.person-answers]
#[test]
fn a_risky_request_has_no_answer_one_key_away() {
    let risky = Need {
        held: Some("rm -rf outside the project".into()),
        care: true,
        ..keys()
    };
    let home = home([risky, store()]);
    let mut queue = entered(&home);
    let shown = "\
>! Rotate the signing keys |Cdx · 4m
   held: rm -rf outside the project
   Run ./scripts/rotate-keys.sh --env staging --dry-run
    Allow once    Reject    Later    Open
 ? Add rate limits";
    assert!(draw(&queue, &home, WIDE).starts_with(shown));
    assert_eq!(
        foot(&queue, &home, WIDE),
        "High-risk permission · Choose an answer  ←→ choose"
    );
    for _ in 0..3 {
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), say(CHOOSE));
    }
    let allow = answer("keys", Given::One("allow_once".into()));
    for code in [Code::Left, Code::Right, Code::Tab] {
        let mut queue = entered(&home);
        press(&mut queue, &home, &[code]);
        assert!(draw(&queue, &home, WIDE).contains("[Allow once]   Reject"));
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), allow);
    }
    // Going away and back asks for the choice again.
    press(&mut queue, &home, &[Code::Right, Code::Down, Code::Up]);
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), say(CHOOSE));
    // A finger has chosen already.
    assert_eq!(tap(&mut queue, &home, "Allow once"), allow);

    // Opening the reader never chooses an answer.
    let mut long = home;
    long.needs[0].text = "./step\n".repeat(30);
    let mut queue = entered(&long);
    let shown = draw(&queue, &long, WIDE);
    assert!(
        shown.contains("Allow once") && !shown.contains('['),
        "{shown}"
    );
    press(&mut queue, &long, &[Code::Enter]);
    press(&mut queue, &long, &[Code::Down; 3]);
    assert_eq!(press(&mut queue, &long, &[Code::Enter]), say(CHOOSE));
    assert_eq!(press(&mut queue, &long, &[Code::Right, Code::Enter]), allow);
}

// [queue.person-answers]
#[test]
fn a_request_that_an_agent_wrote_has_no_answer_chosen_beforehand() {
    let home = home([Need {
        unchecked: true,
        ..keys()
    }]);
    let mut queue = entered(&home);
    assert_eq!(
        foot(&queue, &home, WIDE),
        "Permission · Choose an answer  ←→ choose"
    );
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), say(CHOOSE));
    let allow = answer("keys", Given::One("allow_once".into()));
    assert_eq!(press(&mut queue, &home, &[Code::Right, Code::Enter]), allow);
}

// [queue.person-answers] [queue.show-all]
#[test]
fn another_width_never_moves_the_highlight_to_another_answer() {
    let narrow = cx(95);
    let wide = Cx {
        beside: Some((100, 60)),
        ..cx(50)
    };
    let mut kept = 0;
    for care in [false, true] {
        let home = home([Need {
            care,
            text: "./step\n".repeat(8),
            ..keys()
        }]);
        let need = &home.needs[0];
        let on = |queue: &Queue, cx: &Cx| queue.shown(need, &home, &under(cx)).choice();
        for (from, to) in [(&narrow, &wide), (&wide, &narrow)] {
            for steps in 1..=4 {
                let mut queue = entered(&home);
                let untouched = on(&queue, to);
                press_in(&mut queue, &home, &vec![Code::Right; steps], from);
                let (chosen, then) = (on(&queue, from), on(&queue, to));
                assert!(
                    then == chosen || then == untouched,
                    "{care}: {chosen:?} {then:?}"
                );
                kept += usize::from(then == chosen);
            }
        }
    }
    assert!(kept > 0);
}

#[test]
fn a_long_title_goes_on_in_a_second_row_unless_the_preview_has_it() {
    let long = |from: &str| Need {
        from: from.into(),
        ..store()
    };
    let begins = |need: Need, cx: &Cx, rows| {
        let home = home([need]);
        let queue = entered(&home);
        drawn(queue.lines(&home, cx).into_iter().take(rows).collect())
    };
    let limits = "Add rate limits to every endpoint of the public API";
    let phone = "\
>? Add rate limits to every |Cdx · 4m
   endpoint of the public API";
    assert_eq!(begins(long(limits), &cx(PHONE), 2), phone);
    let words = "Add rate limits to every endpoint of the public API, then write down \
        what each of them allows, and tell the teams that call it";
    let two = "\
>? Add rate limits to every endpoint of the |Cdx · 4m
   public API, then write down what each of them allows,…";
    assert_eq!(begins(long(words), &cx(56), 2), two);
    let one = ">? Add rate limits to every endpoint of the p… |Cdx · 4m";
    assert_eq!(begins(long(words), &column(20), 1), one);
    // One word without a break, and one letter.
    let word = "z".repeat(50);
    let broken = begins(long(&word), &cx(PHONE), 2);
    assert_eq!(broken.matches('z').count(), 50, "{broken}");
    assert_eq!(begins(long("a"), &cx(PHONE), 1), ">? a |Cdx · 4m");
}

#[test]
fn an_error_does_not_look_like_finished_work() {
    let look = Need {
        kind: NeedKind::Review,
        ..login()
    };
    let error = Need {
        failed: true,
        ..look.clone()
    };
    let told = |need: Need| {
        let home = home([need]);
        let queue = entered(&home);
        let first = first_row(&queue, &home);
        (first, foot(&queue, &home, WIDE))
    };
    let row = |sign| format!(">{sign} Compare two libraries |Cdx · 4m");
    let foot = |kind| format!("{kind} · The session  ↵ open");
    // [missions.stop] A progress report can name a mission that is running.
    let progress = Need {
        mission: Some("m-check".into()),
        ..look.clone()
    };
    assert_eq!(told(progress).0, row("•"));
    assert_eq!(told(look), (row("✓"), foot("To look at")));
    assert_eq!(told(error), (row("✗"), foot("Problem")));
}

#[test]
fn a_time_limit_counts_down() {
    let ends = |left: Secs| {
        let home = home([Need {
            until: Some(NOW + left),
            ..store()
        }]);
        let mut queue = entered(&home);
        queue.changed(&home, &cx(WIDE));
        let row = queue.lines(&home, &cx(WIDE)).remove(0);
        let soon = |piece: &Piece| {
            matches!(
                piece,
                Piece::Text {
                    tone: Tone::Soon,
                    ..
                }
            )
        };
        let words = row.text().rsplit(" · ").next().unwrap().to_owned();
        let next = queue.changes_at(NOW).map(|at| at - NOW);
        (words, row.right.iter().any(soon), next)
    };
    // The loop draws it again when the words can change.
    assert_eq!(ends(7_300), ("ends in 2 h".into(), false, Some(41)));
    assert_eq!(ends(250), ("ends in 4 min".into(), false, Some(11)));
    assert_eq!(ends(60), ("ends in 1 min".into(), false, Some(1)));
    assert_eq!(ends(59), ("ends in 59 s".into(), false, Some(1)));
    assert_eq!(ends(10), ("ends in 10 s".into(), false, Some(1)));
    assert_eq!(ends(9), ("ends in 9 s".into(), true, Some(1)));
    assert_eq!(ends(0), ("ends in 0 s".into(), true, None));
}

#[test]
fn the_lines_of_an_edit_have_their_own_colors() {
    let mut need = keys();
    need.text = "Edit file: README.md\n 9  fn a() {\n10 -    old\n10 +    new\n 1 -old\n+x".into();
    let tones: Vec<_> = super::request(&need, 60)
        .iter()
        .map(|(row, _)| match row {
            Piece::Text { tone, .. } => *tone,
            _ => Tone::Dim,
        })
        .collect();
    let text = Tone::Text;
    let changed = [Tone::Removed, Tone::Added, Tone::Removed];
    assert_eq!(tones, [&[text, text][..], &changed, &[text]].concat());
}

#[test]
fn a_refusal_names_its_item_and_brings_it_back() {
    let home = home([keys(), store()]);
    let mut queue = entered(&home);
    let Did::And(Then::Ask(to)) = press(&mut queue, &home, &[Code::Enter]) else {
        panic!("no answer went out");
    };
    let refused = HomeReply::Refused {
        why: Refusal::Changed,
        say: "It changed. Open the session.".into(),
    };
    let said = say("Rotate the signing keys: It changed. Open the session.");
    assert_eq!(queue.reply_to(&to, refused, &home, &cx(WIDE)), said);
    let at = here(&queue, &home, &cx(WIDE));
    assert!(at.starts_with(">? Add rate limits"), "the highlight stays");
    queue.leave();
    assert!(first_row(&queue, &home).contains("Rotate the signing keys"));
}

/// A step in another window: one answer opens it, and the other ends the item.
fn step() -> Need {
    let mut answers = answers(&[("open", "Open browser"), ("dismiss", "Dismiss")]);
    answers[0].opens = true;
    Need {
        kind: NeedKind::SignIn,
        ..need(
            "step",
            "Compare two libraries",
            "Continue in Vapor Browser.",
            Reply::One { answers },
        )
    }
}

fn sign_in_page() -> Need {
    let mut login = Need {
        session: None,
        from: "Claude work".into(),
        text:
            "Use Vapor Browser. Enter codes on Claude’s page. Sign in as builder+work@example.org."
                .into(),
        until: Some(NOW + 600),
        ..step()
    };
    let Reply::One { answers } = &mut login.reply else {
        unreachable!()
    };
    answers[1].id = "cancel_sign_in".into();
    answers[1].label = "Cancel sign-in".into();
    answers[1].opens = false;
    login
}

// [queue.next] [screen.letters]
#[test]
fn a_sign_in_keeps_codes_out_of_the_prompt() {
    for width in [40, 60, 80, 140] {
        let login = sign_in_page();
        let mut screen = at_the_queue((width, 36), feed([login, store()]));
        assert!(in_queue(screen.frame(), "Open browser").is_some());
        screen.input(Input::Paste("sample-pin".into()), 3_000);
        assert!(!in_prompt(&mut screen, "sample-pin"));
        typed(&mut screen, "012345", 4_000, 70);
        assert!(!in_prompt(&mut screen, "012345"));
        typed(&mut screen, "lmn789", 4_500, 55);
        assert!(!in_prompt(&mut screen, "mn789"));
        assert!(
            in_queue(screen.frame(), "Open browser").is_some(),
            "{width}"
        );
        assert!(asked(&mut screen).is_empty());
        screen.settle(5_500);
        screen.input(pressed(Code::Enter), 5_800);
        let requests = asked(&mut screen);
        assert!(
            matches!(&requests[..],
            [HomeRequest::Answer { need, given: Given::One(id), .. }]
                if need == "step" && id == "open"),
            "{width} {requests:?} {:?}",
            on_screen(screen.frame())
        );
        screen.input(pressed(Code::Esc), 6_000);
        typed(&mut screen, "my draft", 6_500, 60);
        assert!(in_prompt(&mut screen, "my draft"));
    }
}

// [screen.letters] A single item has no Later target. Its L shortcut can't
// put a letter in the prompt or prime the next paste to go there.
#[test]
fn a_sign_in_by_itself_keeps_a_partial_paste_out_of_the_prompt() {
    let mut screen = at_the_queue((40, 24), feed([sign_in_page()]));
    typed(&mut screen, "L", 3_000, 40);
    screen.input(Input::PasteStopped("sample".into()), 3_100);
    assert!(!in_prompt(&mut screen, "sample"));
    assert!(in_queue(screen.frame(), "Open browser").is_some());
    assert!(asked(&mut screen).is_empty());
}

// [queue.next] [screen.tap]
#[test]
fn a_sign_in_page_can_be_reached_with_one_tap() {
    for width in [40, 60, 80, 140] {
        for (label, action) in [
            ("Open browser", "open"),
            ("Cancel sign-in", "cancel_sign_in"),
        ] {
            let mut screen = at_the_queue((width, 24), feed([sign_in_page()]));
            let (col, row) = in_queue(screen.frame(), label).expect("action visible");
            screen.input(Input::Tap { col, row }, 3_500);
            assert!(
                matches!(&asked(&mut screen)[..],
                [HomeRequest::Answer { need, given: Given::One(id), .. }]
                    if need == "step" && id == action),
                "{width} {action}"
            );
        }
    }
}

// [queue.next] [queue.show-all] [screen.tap]
#[test]
fn a_sign_in_window_opens_even_if_the_instructions_scroll() {
    for keys in [false, true] {
        let mut screen = at_the_queue((27, 12), feed([sign_in_page()]));
        assert!(in_queue(screen.frame(), "Next").is_some());
        let (col, row) = in_queue(screen.frame(), "Open browser").unwrap();
        if keys {
            screen.input(pressed(Code::Left), 3_000);
            screen.frame();
            screen.input(pressed(Code::Enter), 3_500);
        } else {
            screen.input(Input::Tap { col, row }, 3_500);
        }
        assert!(
            matches!(&asked(&mut screen)[..],
            [HomeRequest::Answer { need, given: Given::One(id), .. }]
                if need == "step" && id == "open"),
            "{:?}",
            on_screen(screen.frame())
        );
    }
}

// [queue.show-all] [queue.next]
#[test]
fn sign_in_actions_work_when_the_instructions_scroll() {
    let mut offer = sign_in_page();
    let Reply::One { answers } = &mut offer.reply else {
        unreachable!()
    };
    answers[1].id = "dismiss".into();
    answers[1].label = "Dismiss".into();
    for (item, label, action) in [
        (sign_in_page(), "Cancel sign-in", "cancel_sign_in"),
        (offer, "Open browser", "open"),
    ] {
        let mut screen = at_the_queue((27, 12), feed([item]));
        assert!(in_queue(screen.frame(), "Next").is_some());
        let (col, row) = in_queue(screen.frame(), label).unwrap();
        screen.input(Input::Tap { col, row }, 3_500);
        assert!(matches!(&asked(&mut screen)[..],
            [HomeRequest::Answer { need, given: Given::One(id), .. }]
                if need == "step" && id == action));
    }
}

// [queue.next] [screen.letters] [screen.widths]
#[test]
fn a_sign_in_hint_keeps_the_window_controls_on_screen() {
    for start in [(27, 12), (40, 12), (140, 36)] {
        for input in [
            Input::Paste("sample-pin".into()),
            Input::PasteStopped("sample".into()),
            pressed(Code::Char('7')),
        ] {
            let mut screen = at_the_queue(start, feed([sign_in_page()]));
            let stopped = matches!(input, Input::PasteStopped(_));
            screen.input(input, 3_000);
            screen.frame();
            if stopped {
                assert!(screen.paste_stopped());
                screen.input(pressed(Code::Esc), 3_050);
                assert!(!screen.paste_stopped());
            }
            screen.resize(27, 12);
            let controls = |screen: &mut Screen| {
                let frame = screen.frame();
                assert!(
                    in_queue(frame, "Cancel sign-in").is_some(),
                    "{start:?} {:?}",
                    on_screen(frame)
                );
                in_queue(frame, "Open browser").unwrap()
            };
            let (col, row) = controls(&mut screen);
            assert!(asked(&mut screen).is_empty());
            screen.input(Input::Tap { col, row }, 3_700);
            let number = screen
                .effects()
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Ask(
                        n,
                        HomeRequest::Answer {
                            given: Given::One(id),
                            ..
                        },
                    ) if id == "open" => Some(n),
                    _ => None,
                })
                .unwrap_or_else(|| {
                    panic!(
                        "{start:?} stopped={stopped} {:?}",
                        on_screen(screen.frame())
                    )
                });
            screen.daemon(FromDaemon::Reply(number, HomeReply::Done), 3_800);
            controls(&mut screen);
        }
    }
}

// [queue.changed] [screen.tap]
#[test]
fn a_sign_in_replaced_during_a_tap_does_not_cancel_the_next_attempt() {
    for width in [40, 60, 80, 140] {
        let mut screen = at_the_queue((width, 36), feed([sign_in_page()]));
        let (col, row) = in_queue(screen.frame(), "Cancel sign-in").unwrap();
        screen.daemon(
            feed([Need {
                seen: "next".into(),
                ..sign_in_page()
            }]),
            3_500,
        );
        screen.input(Input::Tap { col, row }, 3_510);
        assert!(
            !asked(&mut screen)
                .iter()
                .any(|ask| matches!(ask, HomeRequest::Answer {seen,..} if seen == "next"))
        );
    }
}

// [queue.next]
#[test]
fn a_sign_in_answer_points_to_the_window_and_keeps_the_row() {
    let home = home([sign_in_page()]);
    let mut queue = entered(&home);
    let before = draw(&queue, &home, PHONE);
    let Did::And(Then::Ask(to)) = press(&mut queue, &home, &[Code::Enter]) else {
        panic!("no opening action")
    };
    let said = queue.reply_to(&to, HomeReply::Done, &home, &cx(PHONE));
    assert_eq!(
        said,
        Did::And(Then::SignIn {
            request: version(&home.needs[0]),
            opened: true
        })
    );
    assert_eq!(draw(&queue, &home, PHONE), before);
}

// [queue.changed] The old window can be gone when the service reconnects.
#[test]
fn a_sign_in_window_hint_ends_with_its_attempt_even_if_the_reply_is_late() {
    let hint = |screen: &mut Screen| {
        screen
            .frame()
            .rows
            .iter()
            .flat_map(|row| &row.spots)
            .any(|spot| says(&spot.what).contains("Follow the steps"))
    };
    for late in [false, true] {
        let mut screen = at_the_queue((80, 36), feed([sign_in_page()]));
        screen.input(pressed(Code::Enter), 3_000);
        let number = screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(n, HomeRequest::Answer { .. }) => Some(n),
                _ => None,
            })
            .unwrap();
        let done = FromDaemon::Reply(number, HomeReply::Done);
        if !late {
            screen.daemon(done.clone(), 3_100);
            assert!(hint(&mut screen));
        }
        let idle = Need {
            seen: "retry".into(),
            text: "Sign-in timed out.".into(),
            until: None,
            ..sign_in_page()
        };
        screen.daemon(feed([idle]), 4_000);
        if late {
            screen.daemon(done, 4_100);
        }
        assert!(in_queue(screen.frame(), "Sign-in timed out").is_some());
        assert!(!hint(&mut screen), "late = {late}");
    }
}

// [queue.next]
#[test]
fn an_answer_that_opens_a_window_leaves_the_item_until_the_step_is_done() {
    let home = home([step(), store()]);
    let mut queue = entered(&home);
    let before = draw(&queue, &home, WIDE);
    let Did::And(Then::Ask(to)) = press(&mut queue, &home, &[Code::Enter]) else {
        panic!("no answer went out");
    };
    assert_eq!(draw(&queue, &home, WIDE), before);
    // The window takes a moment, and a second press must not ask for it twice.
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "Vapor Browser didn't come forward.".into(),
    };
    let said = say("Compare two libraries: Vapor Browser didn't come forward.");
    assert_eq!(queue.reply_to(&to, refused, &home, &cx(WIDE)), said);
    assert_eq!(draw(&queue, &home, WIDE), before);

    // The person closed the window and wants it again.
    for _ in 0..2 {
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), ask(to.clone()));
        let said = queue.reply_to(&to, HomeReply::Done, &home, &cx(WIDE));
        assert_eq!(said, say(GOES_ON));
        assert_eq!(draw(&queue, &home, WIDE), before);
    }
    assert_eq!(
        press(&mut queue, &home, &[Code::Right, Code::Enter]),
        answer("step", Given::One("dismiss".into()))
    );
    assert!(first_row(&queue, &home).contains("Add rate limits"));
}

#[test]
fn a_refused_answer_is_still_in_its_field() {
    let home = home([name()]);
    let mut queue = entered(&home);
    let Did::And(Then::Ask(to)) = press(&mut queue, &home, &[Code::Char('A'), Code::Enter]) else {
        panic!("no answer went out");
    };
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "Vapor couldn't save that. Try again.".into(),
    };
    queue.reply_to(&to, refused, &home, &cx(WIDE));
    assert!(draw(&queue, &home, WIDE).contains("\n   A\n"));
    // A successful retry settles the answer. It must not come back with the refusal.
    queue.enter(From::Above, &home, &cx(WIDE));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), ask(to.clone()));
    queue.reply_to(&to, HomeReply::Done, &home, &cx(WIDE));
    let empty = Home::empty();
    queue.changed(&empty, &cx(WIDE));
    let rows = queue.lines(&empty, &cx(WIDE));
    assert!(rows.iter().all(|row| row.key == HEAD), "only \"All clear\"");
}

// [queue.person-answers]
#[test]
fn what_arrives_does_not_change_what_the_person_does() {
    let mut now = home([name()]);
    let mut queue = entered(&now);
    press(&mut queue, &now, &[Code::Char('A')]);
    // A new item comes first in the queue. The highlight and the cursor stay.
    now.needs.insert(0, keys());
    queue.changed(&now, &cx(WIDE));
    press(&mut queue, &now, &[Code::Char('B')]);
    assert!(here(&queue, &now, &cx(WIDE)).starts_with(">? Name the new page"));
    assert!(draw(&queue, &now, WIDE).contains("_  AB"));
    // Even if the title stays the same, a new version ends the old question.
    now.needs[1].seen = "2".into();
    now.needs[1].text = "What should the tab be called?".into();
    queue.changed(&now, &cx(WIDE));
    assert!(draw(&queue, &now, WIDE).contains("_  AB"));
    assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
    // Someone else answered it. The next one takes text too, but gets nothing by itself.
    now.needs = vec![Need {
        id: "other".into(),
        ..name()
    }];
    queue.changed(&now, &cx(WIDE));
    assert_eq!(press(&mut queue, &now, &[Code::Char('C')]), Did::Done);
    assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
    assert!(draw(&queue, &now, WIDE).contains("_  ABC"));
    press(&mut queue, &now, &[Code::Esc, Code::Char('D')]);
    assert!(draw(&queue, &now, WIDE).contains("_  D"));
}

// [queue.answer-once] [queue.changed]
#[test]
fn a_replacement_that_also_takes_text_cannot_take_the_open_answer() {
    for (question, first) in [(name(), "Page"), (store(), "")] {
        let mut now = home([question]);
        let mut queue = entered(&now);
        if now.needs[0].reply != Reply::Text {
            tap(&mut queue, &now, "Other…");
        }
        if !first.is_empty() {
            queue.paste(first, &now, &cx(WIDE));
        }
        let old = now.needs[0].from.clone();
        let next = &mut now.needs[0];
        next.seen = "2".into();
        next.from = "Name the tab".into();
        next.text = "What should the tab be called?".into();
        queue.changed(&now, &cx(WIDE));
        assert!(first_row(&queue, &now).contains(&old));
        assert_eq!(queue.paste("s", &now, &cx(WIDE)), Did::Done);
        assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
        let shown = draw(&queue, &now, WIDE);
        assert!(shown.contains("Esc closes this.") && shown.contains(&format!("_  {first}s")));
        press(&mut queue, &now, &[Code::Esc]);
        assert!(first_row(&queue, &now).contains("Name the tab"));
        if now.needs[0].reply != Reply::Text {
            tap(&mut queue, &now, "Other…");
        }
        assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
        queue.paste("Tabs", &now, &cx(WIDE));
        assert_eq!(
            press(&mut queue, &now, &[Code::Enter]),
            ask(HomeRequest::Answer {
                need: now.needs[0].id.clone(),
                seen: "2".into(),
                given: Given::Text("Tabs".into()),
            })
        );
    }
}

#[test]
fn the_highlight_stays_in_the_queue_when_its_item_is_gone() {
    let mut now = home([keys(), store()]);
    let mut queue = entered(&now);
    press(&mut queue, &now, &[Code::Down]);
    now.needs.pop();
    queue.changed(&now, &cx(WIDE));
    assert!(first_row(&queue, &now).starts_with('>'));
    assert!(draw(&queue, &now, WIDE).contains("[Allow once]"));
}

#[test]
fn a_changed_request_starts_at_its_first_answer() {
    let mut now = home([keys()]);
    let mut queue = entered(&now);
    press(&mut queue, &now, &[Code::Right]);
    now.needs[0].seen = "2".into();
    queue.changed(&now, &cx(WIDE));
    assert!(draw(&queue, &now, WIDE).contains("[Allow once]"));
}

#[test]
fn only_the_persons_own_words_are_saved() {
    let mut before = home([name(), keys()]);
    let mut queue = entered(&before);
    press(&mut queue, &before, &[Code::Char('A')]);
    let saved = queue.save();
    let text = saved.to_string();
    assert!(text.contains("\"A\"") && !text.contains("called") && !text.contains("scripts"));
    let mut queue = Queue::default();
    queue.restore(saved);
    queue.changed(&before, &cx(WIDE));
    assert!(draw(&queue, &before, WIDE).contains("\n_  A\n"));
    queue.leave();
    before.needs.remove(0);
    queue.changed(&before, &cx(WIDE));
    assert_eq!(queue.save(), Value::Object(serde_json::Map::new()));
}

// [queue.answer-once]
#[test]
fn a_saved_answer_only_returns_to_the_same_question_and_version() {
    let before = home([name()]);
    let mut queue = entered(&before);
    queue.paste("Pages", &before, &cx(WIDE));
    let saved = queue.save();
    let mut replacement = name();
    replacement.seen = "2".into();
    let after = home([replacement]);

    // The person resumed writing before the daemon sent the replacement.
    let mut resumed = Queue::default();
    resumed.restore(saved.clone());
    resumed.enter(From::Above, &before, &cx(WIDE));
    resumed.changed(&after, &cx(WIDE));
    assert!(draw(&resumed, &after, WIDE).contains("_  Pages"));
    assert_eq!(press(&mut resumed, &after, &[Code::Enter]), Did::Done);

    // The cursor still belongs to the first question when its replacement arrives.
    let mut resumed = Queue::default();
    resumed.restore(saved);
    resumed.changed(&after, &cx(WIDE));
    assert!(draw(&resumed, &after, WIDE).contains("_  Pages"));
    assert_eq!(press(&mut resumed, &after, &[Code::Enter]), Did::Done);

    // A draft left behind in a closed field never appears on the replacement.
    queue.leave();
    let saved = queue.save();
    let unversioned = serde_json::json!({"name": {"text": "Pages", "folds": [], "at": 5}});
    for (saved, now) in [(saved, &after), (unversioned, &before)] {
        let mut queue = Queue::default();
        queue.restore(saved);
        // A saved screen can draw before the first update from the daemon.
        assert!(!draw(&queue, now, WIDE).contains("Pages"));
        queue.changed(now, &cx(WIDE));
        queue.enter(From::Above, now, &cx(WIDE));
        assert_eq!(press(&mut queue, now, &[Code::Enter]), Did::Done);
        assert!(!queue.save().to_string().contains("Pages"));
    }
}

// ---- On the whole screen ----

/// The place of these words on screen.
fn place(frame: &Frame, words: &str) -> Option<(u16, u16)> {
    frame.rows.iter().find_map(|line| {
        let spot = line.spots.iter().find(
            |spot| matches!(&spot.what, What::Words(text, _) if text.as_str().trim() == words),
        )?;
        Some((spot.x + spot.width / 2, line.y))
    })
}

fn feed(needs: impl IntoIterator<Item = Need>) -> FromDaemon {
    let mut home = home(needs);
    // Without a login, the screen would show how to add one.
    home.usage.outlook = Outlook::NotRead;
    FromDaemon::Event(HomeEvent::All(Box::new(home)))
}

/// Everything that went to the daemon.
fn asked(screen: &mut Screen) -> Vec<HomeRequest> {
    let effects = screen.effects().into_iter();
    let asked = effects.filter_map(|effect| match effect {
        Effect::Ask(_, request) => Some(request),
        _ => None,
    });
    asked.collect()
}

/// A pane of this size, with the highlight on the first of these items since the second second.
fn at_the_queue((cols, rows): (u16, u16), first: FromDaemon) -> Screen {
    let mut screen = Screen::new(screen::parts(), None, None);
    screen.resize(cols, rows);
    screen.clock(NOW, 0);
    screen.daemon(first, 1_000);
    screen.frame();
    screen.settle(1_500);
    screen.input(pressed(Code::Down), 2_000);
    screen.frame();
    screen
}

fn pressed(code: Code) -> Input {
    Input::Key(Key::plain(code))
}

/// The items that this answers.
fn answered(screen: &mut Screen, input: Input, ms: u64) -> Vec<String> {
    screen.input(input, ms);
    screen.frame();
    let asked = asked(screen).into_iter();
    let answers = asked.filter_map(|request| match request {
        HomeRequest::Answer { need, .. } => Some(need),
        _ => None,
    });
    answers.collect()
}

/// Nothing was answered.
const NONE: [&str; 0] = [];

// [queue.first] [screen.tap] A long question that fits should take one click.
#[test]
fn inline_answers_are_available_before_focusing_the_only_request() {
    let question = Need {
        text: "Which store should hold the counters?\n\nCompare both stores.\nFirst region\nSecond region\nThird region\nFourth region\nEnd of comparison.".into(),
        ..store()
    };
    for cols in [40, 60, 80, 120] {
        let mut screen = Screen::new(screen::parts(), None, None);
        screen.resize(cols, 40);
        screen.clock(NOW, 0);
        screen.daemon(feed([question.clone()]), 1_000);
        let frame = screen.frame();
        assert!(in_queue(frame, "End of comparison.").is_some(), "{cols}");
        assert!(in_queue(frame, "Show actions").is_none(), "{cols}");
        assert!(in_queue(frame, "Show all").is_none(), "{cols}");
        assert!(spots(frame).any(|spot| {
            spot.tap.is_some()
                && matches!(&spot.what, What::Words(words, Tone::Title) if words.as_str().trim() == "Postgres")
        }), "answer on the first frame at {cols}");
        let (col, row) = place(frame, "Postgres").expect("answer in the first frame");
        screen.input(Input::Tap { col, row }, 2_000);
        assert!(asked(&mut screen).contains(&HomeRequest::Answer {
            need: "store".into(),
            seen: "1".into(),
            given: Given::One("1".into()),
        }));
    }
}

fn long_permission() -> Need {
    Need {
        text: (1..=112).map(|n| format!("Step {n:03}\n")).collect(),
        unchecked: true,
        ..keys()
    }
}

// [queue.show-all] [screen.foot] [queue.answer-once] [queue.person-answers]
#[test]
fn enter_sends_the_highlighted_answer_after_jumping_to_the_last_page() {
    let long = long_permission();
    for cols in [40, 60, 72, 80, 120] {
        for (label, id) in [("Allow once", "allow_once"), ("Reject", "reject_once")] {
            let mut screen = at_the_queue((cols, 36), feed([long.clone(), store()]));
            assert_eq!(lit(screen.frame()), None);
            let (col, row) = in_queue(screen.frame(), "End").unwrap();
            assert_eq!(answered(&mut screen, Input::Tap { col, row }, 3_000), NONE);
            assert_eq!(answered(&mut screen, pressed(Code::Right), 3_500), NONE);
            if id == "reject_once" {
                assert_eq!(answered(&mut screen, pressed(Code::Right), 3_600), NONE);
            }
            let frame = screen.frame();
            assert!(in_queue(frame, "Step 112").is_some(), "{cols}");
            assert_eq!(lit(frame).as_deref(), Some(label));
            assert_eq!(enter(frame).as_deref(), Some("send"));
            screen.input(pressed(Code::Enter), 3_610);
            assert_eq!(
                asked(&mut screen),
                [HomeRequest::Answer {
                    need: long.id.clone(),
                    seen: long.seen.clone(),
                    given: Given::One(id.into()),
                }],
                "{cols} {label}"
            );
            assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_615), NONE);
        }
    }
}

// [queue.changed] [queue.person-answers] [screen.guard]
#[test]
fn a_changed_request_drops_the_highlighted_answer_and_the_page() {
    let long = long_permission();
    let mut screen = at_the_queue((60, 24), feed([long.clone()]));
    let (col, row) = in_queue(screen.frame(), "End").unwrap();
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 3_000), NONE);
    assert_eq!(answered(&mut screen, pressed(Code::Right), 3_500), NONE);
    assert_eq!(lit(screen.frame()).as_deref(), Some("Allow once"));
    assert!(in_queue(screen.frame(), "Step 112").is_some());

    let replacement = Need {
        seen: "2".into(),
        text: long.text.replace("Step 001", "New plan"),
        ..long
    };
    screen.daemon(feed([replacement]), 4_000);
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_010), NONE);
    assert!(in_queue(screen.frame(), "New plan").is_some());
    assert_eq!(lit(screen.frame()), None);
    assert_eq!(enter(screen.frame()).as_deref(), Some("read"));
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_500), NONE);
    assert!(screen.frame().pages.is_some());
}

// [queue.show-all] [queue.first] [screen.tap]
#[test]
fn inline_scroll_keeps_the_actions_and_next_request_in_place() {
    let long = Need {
        text: "Review changes".into(),
        detail: Some((0..80).map(|n| format!("File {n:02}\n")).collect()),
        ..keys()
    };
    for cols in [40, 60, 80, 120] {
        let mut screen = at_the_queue((cols, 36), feed([long.clone(), store()]));
        let frame = screen.frame();
        assert!(in_queue(frame, "Show all").is_none(), "{cols}");
        let allow = place(frame, "Allow once").expect("visible action");
        let next = in_queue(frame, "Add rate limits");
        if cols >= 60 {
            assert!(next.is_some(), "{cols}");
        }
        let (col, row) = in_queue(frame, "File 00").unwrap();
        let wheel = Input::Wheel { by: 2, col, row };
        assert_eq!(answered(&mut screen, wheel, 3_000), NONE);
        let frame = screen.frame();
        assert!(in_queue(frame, "File 00").is_none(), "{cols}");
        assert!(in_queue(frame, "File 01").is_some(), "{cols}");
        assert_eq!(place(frame, "Allow once"), Some(allow));
        assert_eq!(in_queue(frame, "Add rate limits"), next);
        assert_eq!(answered(&mut screen, pressed(Code::PageDown), 3_500), NONE);
        assert!(in_queue(screen.frame(), "File 01").is_none());
        assert_eq!(place(screen.frame(), "Allow once"), Some(allow));
        let (col, row) = place(screen.frame(), "End").unwrap();
        assert_eq!(answered(&mut screen, Input::Tap { col, row }, 4_000), NONE);
        assert!(in_queue(screen.frame(), "File 79").is_some());
        let (col, row) = allow;
        assert_eq!(
            answered(&mut screen, Input::Tap { col, row }, 4_500),
            ["keys"]
        );
        assert_eq!(answered(&mut screen, Input::Tap { col, row }, 4_505), NONE);
    }
}

// [queue.show-all] [screen.guard] An inline action belongs to the request
// in the list even when the preview shows something else.
#[test]
fn inline_answers_work_while_the_preview_shows_the_models() {
    let mut home = sample::busy();
    home.needs.clear();
    let mut screen = Screen::new(screen::parts(), None, None);
    screen.resize(120, 60);
    screen.clock(NOW, 0);
    let feed = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
    screen.daemon(feed(home.clone()), 1_000);
    screen.frame();
    assert_eq!(answered(&mut screen, pressed(Code::Tab), 2_000), NONE);
    // The request arrives after the preview starts showing models.
    home.version += 1;
    home.needs = vec![Need {
        text: (0..12).map(|n| format!("Step {n:02}\n")).collect(),
        ..keys()
    }];
    screen.daemon(feed(home), 2_500);
    let frame = screen.frame();
    assert!(in_queue(frame, "Next").is_some(), "{:?}", on_screen(frame));
    assert!(place(frame, "Step 11").is_none());
    let (col, row) = in_queue(frame, "Allow once").unwrap();
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 2_550), NONE);
    assert!(in_queue(screen.frame(), "Allow once").is_some());
    assert_eq!(
        answered(&mut screen, Input::Tap { col, row }, 3_000),
        ["keys"]
    );
}

// [queue.show-all] [screen.tap]
#[test]
fn inline_next_stays_with_the_first_request_when_tapped_from_below() {
    let long = Need {
        text: (0..80).map(|n| format!("Step {n:02}\n")).collect(),
        ..keys()
    };
    let mut screen = at_the_queue((80, 36), feed([long, store()]));
    for time in [3_000, 4_000] {
        assert_eq!(answered(&mut screen, pressed(Code::Down), time), NONE);
    }
    let frame = screen.frame();
    assert!(
        in_queue(frame, "Step 00").is_some(),
        "{:?}",
        on_screen(frame)
    );
    let allow = in_queue(frame, "Allow once").unwrap();
    let (col, row) = in_queue(frame, "Next").unwrap();
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 5_000), NONE);
    let frame = screen.frame();
    assert_eq!(
        in_queue(frame, "Allow once"),
        Some(allow),
        "{:?}",
        on_screen(frame)
    );
    assert!(in_queue(frame, "Step 00").is_none());
}

// [queue.show-all] [queue.person-answers] [queue.answer-once]
#[test]
fn inline_pages_reach_every_line_and_send_only_the_chosen_answer() {
    let long = Need {
        text: (0..24).map(|n| format!("Step {n:02}\n")).collect(),
        care: true,
        ..keys()
    };
    for (cols, rows) in [(34, 15), (40, 20), (60, 24), (80, 30), (120, 36)] {
        for taps in [false, true] {
            let mut screen = at_the_queue((cols, rows), feed([long.clone()]));
            let mut ms = 3_000;
            let mut seen = HashSet::new();
            let allow = place(screen.frame(), "Allow once").expect("answer in the list");
            for _ in 0..24 {
                let frame = screen.frame();
                assert_eq!(place(frame, "Allow once"), Some(allow), "{cols}");
                assert_eq!(lit(frame), None, "{cols}");
                seen.extend((0..24).filter(|n| in_queue(frame, &format!("Step {n:02}")).is_some()));
                if seen.contains(&23) {
                    break;
                }
                let next = if taps {
                    let (col, row) = place(frame, "Next").expect("page control");
                    Input::Tap { col, row }
                } else {
                    pressed(Code::PageDown)
                };
                assert_eq!(answered(&mut screen, next, ms), NONE);
                ms += 500;
            }
            assert_eq!(seen.len(), 24, "{cols} taps={taps} {seen:?}");
            let send = if taps {
                let (col, row) = allow;
                Input::Tap { col, row }
            } else {
                assert_eq!(answered(&mut screen, pressed(Code::Right), ms), NONE);
                ms += 500;
                assert_eq!(lit(screen.frame()).as_deref(), Some("Allow once"));
                pressed(Code::Enter)
            };
            assert_eq!(
                answered(&mut screen, send.clone(), ms),
                ["keys"],
                "{cols} taps={taps}"
            );
            assert_eq!(answered(&mut screen, send, ms + 5), NONE);
        }
    }
}

fn wrapped_question() -> Need {
    let first = "Share one counter across all regions and accept the extra network delay";
    let second = "Use separate counters in each region and reconcile the totals overnight";
    let text = format!(
        "Where should counters live?
We serve requests in several regions.
Each region has a fast local store.
The shared store is further away.
Cross-region reads add latency.
Local counts can drift.
Which option should we use?

› 1. {first}
  2. {second}
  3. Other

enter submit   ⌃] skip   ⇧→ main prompt"
    );
    Need {
        seen: "question-1".into(),
        text,
        reply: Reply::One {
            answers: answers(&[("pick-1", first), ("pick-2", second), ("other", "Other…")]),
        },
        ..store()
    }
}

// [queue.show-all] [queue.answer-once] [queue.person-answers]
#[test]
fn other_sends_the_draft_once_after_reading_wrapped_choices() {
    // At 42 and 53 rows, opening the editor takes a line from a
    // question that fit. At 45 it already scrolls. At 35 use the reader.
    for (rows, reader) in [(42, false), (53, false), (45, false), (35, true)] {
        for tap in [false, true] {
            let mut home = sample::busy();
            home.needs = vec![wrapped_question()];
            let event = FromDaemon::Event(HomeEvent::All(Box::new(home)));
            let mut screen = at_the_queue((72, rows), event);
            if reader {
                assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
            }
            let mut ms = 4_000;
            for _ in 0..15 {
                if in_queue(screen.frame(), "main prompt").is_some() {
                    break;
                }
                assert_eq!(answered(&mut screen, pressed(Code::PageDown), ms), NONE);
                ms += 500;
            }
            let frame = screen.frame();
            assert!(in_queue(frame, "main prompt").is_some(), "{rows}");
            let scrolls = in_queue(frame, "Next").is_some();
            let (col, row) = place(frame, "Other…").unwrap();
            assert_eq!(answered(&mut screen, Input::Tap { col, row }, ms), NONE);
            assert!(place(screen.frame(), "Send").is_none());
            let reply = "Compare both with a load test";
            assert_eq!(
                answered(&mut screen, Input::Paste(reply.into()), ms + 1_000),
                NONE
            );
            assert!(in_queue(screen.frame(), reply).is_some());
            if matches!(rows, 42 | 53) {
                assert!(
                    !scrolls && in_queue(screen.frame(), "Next").is_some(),
                    "{rows}"
                );
            }
            if tap {
                let (col, row) = place(screen.frame(), "Send").expect("Send beside Other");
                screen.input(Input::Tap { col, row }, ms + 1_500);
            } else {
                screen.input(pressed(Code::Enter), ms + 1_050);
            }
            let sent = asked(&mut screen);
            let answers = sent
                .iter()
                .filter(|r| matches!(r, HomeRequest::Answer { .. }));
            assert_eq!(
                answers.collect::<Vec<_>>(),
                [&HomeRequest::Answer {
                    need: "store".into(),
                    seen: "question-1".into(),
                    given: Given::Text(reply.into()),
                }],
                "{rows} tap={tap}"
            );
            assert_eq!(
                answered(&mut screen, pressed(Code::Enter), ms + 1_550),
                NONE
            );
        }
    }
}

// [queue.answer-once] [screen.guard]
#[test]
fn a_new_send_button_does_not_delay_enter_for_a_short_question() {
    for tap in [true, false] {
        let short = Need {
            text: "Which?".into(),
            ..store()
        };
        let mut screen = at_the_queue((80, 30), feed([short]));
        let (input, reply) = if tap {
            let (col, row) = place(screen.frame(), "Other…").unwrap();
            assert_eq!(answered(&mut screen, Input::Tap { col, row }, 3_000), NONE);
            (Input::Paste("Try both".into()), "Try both")
        } else {
            for ms in [3_000, 3_500] {
                assert_eq!(answered(&mut screen, pressed(Code::Right), ms), NONE);
            }
            (pressed(Code::Char('X')), "X")
        };
        assert_eq!(answered(&mut screen, input, 4_000), NONE);
        assert!(place(screen.frame(), "Send").is_some());
        screen.input(pressed(Code::Enter), 4_050);
        assert_eq!(
            asked(&mut screen),
            [HomeRequest::Answer {
                need: "store".into(),
                seen: "1".into(),
                given: Given::Text(reply.into()),
            }],
            "tap={tap}"
        );
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_100), NONE);
    }
}

// [queue.changed] [queue.show-all] [screen.tap]
#[test]
fn other_keeps_the_draft_and_send_works_from_the_first_page() {
    let mut screen = at_the_queue((60, 24), feed([wrapped_question()]));
    let tap = |screen: &mut Screen, label, ms| {
        let (col, row) = place(screen.frame(), label).unwrap();
        assert_eq!(answered(screen, Input::Tap { col, row }, ms), NONE);
    };
    tap(&mut screen, "Other…", 3_000);
    assert_eq!(
        answered(&mut screen, Input::Paste("Try both".into()), 3_500),
        NONE
    );
    tap(&mut screen, "Other…", 4_000);
    assert_eq!(answered(&mut screen, pressed(Code::Char('.')), 4_100), NONE);
    assert!(in_queue(screen.frame(), "Try both.").is_some());
    assert!(in_queue(screen.frame(), "Where should counters live?").is_some());
    assert!(in_queue(screen.frame(), "Next").is_some());
    let (col, row) = place(screen.frame(), "Send").unwrap();
    screen.input(Input::Tap { col, row }, 4_600);
    assert_eq!(asked(&mut screen), [said(&wrapped_question(), "Try both.")]);
}

// [screen.widths] [queue.show-all] The draft and long options share a phone pane.
#[test]
fn a_wrapped_other_draft_leaves_room_for_the_question() {
    let mut request = wrapped_question();
    request.from = "Add rate limits to the public API".into();
    let mut screen = at_the_queue((40, 20), feed([request]));
    for (n, key) in [Code::Right, Code::Right, Code::Right, Code::Enter]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            answered(&mut screen, pressed(key), 3_000 + n as u64 * 500),
            NONE
        );
    }
    assert_eq!(
        answered(&mut screen, Input::Paste("Try both".into()), 5_000),
        NONE
    );
    let frame = screen.frame();
    let send = place(frame, "Send").unwrap();
    let title = in_queue(frame, "Add rate").expect("title above the draft");
    assert!(in_queue(frame, "Where should").is_some());
    assert!(in_queue(frame, "We serve").is_some());
    assert_eq!(answered(&mut screen, pressed(Code::PageDown), 5_500), NONE);
    assert_eq!(in_queue(screen.frame(), "Add rate"), Some(title));
    assert_eq!(place(screen.frame(), "Send"), Some(send));
    assert!(in_queue(screen.frame(), "Try both").is_some());
}

// [queue.show-all] [queue.changed] [screen.guard]
#[test]
fn inline_scroll_leaves_focus_alone_and_resets_for_new_words_or_width() {
    let long = Need {
        text: (0..50).map(|n| format!("Part {n:02}\n")).collect(),
        ..keys()
    };
    let mut screen = Screen::new(screen::parts(), None, None);
    screen.resize(80, 30);
    screen.clock(NOW, 0);
    screen.daemon(feed([long.clone()]), 1_000);
    let (col, row) = in_queue(screen.frame(), "Part 00").unwrap();
    let wheel = Input::Wheel {
        by: i16::MAX,
        col,
        row,
    };
    assert_eq!(answered(&mut screen, wheel, 1_500), NONE);
    let frame = screen.frame();
    assert!(in_queue(frame, "Part 49").is_some());
    assert_eq!(frame.rows[frame.target().unwrap()].which, Which::Prompt);
    screen.resize(40, 30);
    let (col, row) = in_queue(screen.frame(), "Part 00").unwrap();
    assert_eq!(
        answered(&mut screen, Input::Wheel { by: 5, col, row }, 2_000),
        NONE
    );
    assert!(in_queue(screen.frame(), "Part 05").is_some());
    let (col, row) = place(screen.frame(), "Allow once").unwrap();
    let replacement = Need {
        seen: "2".into(),
        ..long
    };
    screen.daemon(feed([replacement]), 2_500);
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 2_500), NONE);
    assert!(in_queue(screen.frame(), "Part 00").is_some());
    screen.input(Input::Tap { col, row }, 3_000);
    assert_eq!(
        asked(&mut screen),
        [HomeRequest::Answer {
            need: "keys".into(),
            seen: "2".into(),
            given: Given::One("allow_once".into()),
        }]
    );
}

// [queue.first] [queue.changed] [queue.person-answers]
#[test]
fn the_remaining_question_keeps_its_place_and_draft_when_the_list_shrinks() {
    let question = Need {
        text: (0..48).map(|n| format!("Option {n:02}\n")).collect(),
        ..store()
    };
    let mut screen = at_the_queue((80, 30), feed([keys(), question.clone()]));
    let (col, row) = in_queue(screen.frame(), "Add rate limits").unwrap();
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 3_000), NONE);
    let (col, row) = place(screen.frame(), "Other…").unwrap();
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 3_500), NONE);
    assert_eq!(
        answered(&mut screen, Input::Paste("SQLite".into()), 4_000),
        NONE
    );
    assert_eq!(answered(&mut screen, pressed(Code::PageDown), 4_500), NONE);
    assert!(in_queue(screen.frame(), "Option 00").is_none());
    screen.daemon(feed([question]), 5_000);
    let frame = screen.frame();
    assert!(in_queue(frame, "Option 00").is_none());
    assert!(in_queue(frame, "SQLite").is_some());
    assert!(place(frame, "Postgres").is_some());
    screen.input(pressed(Code::Enter), 5_500);
    assert_eq!(asked(&mut screen), [said(&store(), "SQLite")]);
}

// [screen.guard] [queue.show-all] Matching words on a new page need their own time on screen.
#[test]
fn repeated_lines_keep_the_guard_on_the_current_page() {
    let long = Need {
        text: "Check the next file.\n".repeat(30),
        ..keys()
    };
    let mut screen = at_the_queue((60, 24), feed([long]));
    assert_eq!(answered(&mut screen, pressed(Code::Right), 3_000), NONE);
    for step in 0..30 {
        assert_eq!(
            answered(&mut screen, pressed(Code::PageDown), 3_500 + step),
            NONE
        );
    }
    assert!(in_queue(screen.frame(), "30/30").is_some());
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_550), NONE);
    assert!(in_queue(screen.frame(), "30/30").is_some());
    assert_eq!(lit(screen.frame()).as_deref(), Some("Allow once"));
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_000), ["keys"]);
}

// [screen.rows] [screen.widths] [queue.person-answers]
#[test]
fn wrapped_choices_follow_terminal_arrows_on_the_screen() {
    for cols in [40, 60, 80, 120] {
        let mut screen = at_the_queue((cols, 32), feed([branches(), store()]));
        let selected = |frame: &Frame| {
            frame
                .rows
                .iter()
                .filter(|row| row.which == Which::Queue)
                .find_map(|row| {
                    row.spots.iter().find_map(|spot| match &spot.what {
                        What::Words(_, Tone::On) => Some((row.y, spot.tap.clone())),
                        _ => None,
                    })
                })
                .expect("a visible answer")
        };
        let first = selected(screen.frame());
        let mut parser = Parser::default();
        let mut keys = Vec::new();
        parser.feed(b"\x1b[B\x1b[A", &mut keys);
        let [down, up]: [Input; 2] = keys.try_into().unwrap();
        assert_eq!(answered(&mut screen, down, 3_000), NONE);
        let second = selected(screen.frame());
        assert!(first.0 < second.0, "{cols}: {first:?} -> {second:?}");
        assert_ne!(first.1, second.1);
        assert_eq!(answered(&mut screen, up, 4_000), NONE);
        assert_eq!(selected(screen.frame()), first, "{cols}");
        assert_eq!(
            answered(&mut screen, pressed(Code::Enter), 5_000),
            ["branch"]
        );
    }
}

// [queue.first] [screen.widths]
#[test]
fn the_sign_precedes_the_request_even_in_a_short_or_narrow_pane() {
    let title = "Rotate the signing keys today";
    for size in [
        (40, 20),
        (51, 20),
        (60, 20),
        (80, 24),
        (95, 30),
        (120, 15),
        (220, 60),
    ] {
        let mut need = keys();
        need.from = title.into();
        let mut screen = at_the_queue(size, feed([need]));
        let frame = screen.frame();
        let row = &frame.rows[frame.main().unwrap()];
        assert_eq!(row.which, Which::Queue);
        assert!(
            matches!(&row.spots[0].what, What::Words(mark, Tone::Caution) if mark.as_str() == "!"),
            "{size:?}"
        );
        let What::Words(name, Tone::Title) = &row.spots[2].what else {
            panic!("{size:?}");
        };
        let narrow = size.0 == 40;
        let first = if narrow {
            "Rotate the signing keys"
        } else {
            title
        };
        assert_eq!(name.as_str(), first, "{size:?}");
        assert_eq!(row.spots[2].x, row.spots[0].x + 2);
        // What doesn't fit goes on in the next row.
        assert_eq!(place(frame, "today").is_some(), narrow, "{size:?}");
    }
}

// [queue.person-answers] [queue.changed]
#[test]
fn the_rest_of_an_answer_never_starts_a_session_when_the_request_goes_away() {
    let day = |needs| {
        let mut home = sample::quiet();
        home.needs = needs;
        FromDaemon::Event(HomeEvent::All(Box::new(home)))
    };
    for cols in [40, 60, 80, 220] {
        for first in ["", "Bec"] {
            let mut screen = at_the_queue((cols, 30), day(vec![name()]));
            if !first.is_empty() {
                screen.input(Input::Paste(first.into()), 2_100);
            }
            screen.daemon(day(vec![]), 3_000);
            let frame = screen.frame();
            assert!(place(frame, "Name the new page").is_some());
            assert!(place(frame, if first.is_empty() { HINT } else { first }).is_some());
            let words = on_screen(frame);
            assert!(
                words.contains("Esc") && words.contains("answer."),
                "{words:?}"
            );

            screen.input(pressed(Code::Char('a')), 4_000);
            screen.input(Input::Paste("use it is clearer".into()), 4_100);
            // The same ID can even return. It must not inherit these words.
            if first.is_empty() {
                screen.daemon(day(vec![name()]), 5_000);
            }
            screen.frame();
            asked(&mut screen);
            screen.input(pressed(Code::Enter), 7_000);
            let frame = screen.frame();
            let text = format!("{first}ause it is clearer");
            assert!(place(frame, &text).is_some(), "{cols}");
            assert!(
                frame
                    .rows
                    .iter()
                    .any(|r| r.which == Which::Queue && r.cursor.is_some())
            );
            assert!(
                !asked(&mut screen)
                    .iter()
                    .any(|r| matches!(r, HomeRequest::Start { .. } | HomeRequest::Answer { .. }))
            );
            let saved = screen.save(None);
            screen = Screen::new(screen::parts(), Some(saved), None);
            screen.resize(cols, 30);
            screen.clock(NOW, 0);
            assert!(place(screen.frame(), &text).is_some());
            assert!(place(screen.frame(), "Name the new page").is_some());
            screen.input(pressed(Code::Enter), 7_500);
            assert!(!asked(&mut screen).iter().any(|request| matches!(
                request,
                HomeRequest::Answer { .. } | HomeRequest::Start { .. }
            )));
            screen.input(pressed(Code::Esc), 8_000);
            assert!(
                !screen.save(None).parts["queue"]
                    .to_string()
                    .contains("clearer")
            );
            assert!(place(screen.frame(), &text).is_none());
        }
    }
}

#[test]
fn an_empty_other_field_stays_when_the_choices_disappear() {
    let mut now = home([store()]);
    let mut queue = entered(&now);
    press(&mut queue, &now, &[Code::Right, Code::Right, Code::Enter]);
    assert!(draw(&queue, &now, WIDE).contains("_  Write an answer"));
    now.needs[0].seen = "2".into();
    now.needs[0].reply = Reply::Pane;
    queue.changed(&now, &cx(WIDE));
    assert_eq!(queue.paste("still here", &now, &cx(WIDE)), Did::Done);
    assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
    assert!(draw(&queue, &now, WIDE).contains("_  still here"));
    press(&mut queue, &now, &[Code::Esc]);
    assert!(!draw(&queue, &now, WIDE).contains("still here"));
}

// [queue.changed] [queue.answer-once]
#[test]
fn an_answer_that_crosses_a_new_question_keeps_the_persons_words() {
    let words = "What the old site called it";
    for refusal_first in [false, true] {
        let mut now = home([name()]);
        let mut queue = entered(&now);
        queue.paste(words, &now, &cx(WIDE));
        let Did::And(Then::Ask(to)) = press(&mut queue, &now, &[Code::Enter]) else {
            panic!("no answer went out");
        };
        let refuse = |queue: &mut Queue, now: &Home| {
            let refused = HomeReply::Refused {
                why: Refusal::Changed,
                say: "It changed. Read it again.".into(),
            };
            let said = say("Name the new page: It changed. Read it again.");
            assert_eq!(queue.reply_to(&to, refused, now, &cx(WIDE)), said);
        };
        if refusal_first {
            refuse(&mut queue, &now);
            assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
        }
        now.needs[0].seen = "2".into();
        now.needs[0].from = "Name the tab".into();
        now.needs[0].text = "What should the tab be called?".into();
        queue.changed(&now, &cx(WIDE));
        if !refusal_first {
            refuse(&mut queue, &now);
        }
        let shown = draw(&queue, &now, WIDE);
        assert!(shown.contains(words), "{shown}");
        assert!(shown.contains("Name the new page") && shown.contains("Esc closes this."));
        assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
        let saved = queue.save();
        let mut queue = Queue::default();
        queue.restore(saved);
        assert!(draw(&queue, &now, WIDE).contains(words));
        press(&mut queue, &now, &[Code::Esc]);
        assert!(!queue.save().to_string().contains(words));
        let shown = draw(&queue, &now, WIDE);
        assert!(
            shown.contains("Name the tab") && !shown.contains(words),
            "{shown}"
        );
        assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
    }
}

// [queue.changed]
#[test]
fn a_late_refusal_never_replaces_another_finished_answer() {
    let mut now = home([name()]);
    let mut queue = entered(&now);
    let send = |queue: &mut Queue, now: &Home, words| {
        queue.paste(words, now, &cx(WIDE));
        let Did::And(Then::Ask(to)) = press(queue, now, &[Code::Enter]) else {
            panic!("no answer went out");
        };
        to
    };
    let page = send(&mut queue, &now, "Pages");
    now.needs[0].seen = "2".into();
    now.needs[0].from = "Name the tab".into();
    queue.changed(&now, &cx(WIDE));
    queue.enter(From::Above, &now, &cx(WIDE));
    let tab = send(&mut queue, &now, "Tabs");
    now.needs.clear();
    queue.changed(&now, &cx(WIDE));

    let refused = HomeReply::Refused {
        why: Refusal::Changed,
        say: "It changed.".into(),
    };
    queue.reply_to(&tab, refused.clone(), &now, &cx(WIDE));
    queue.reply_to(&page, refused, &now, &cx(WIDE));
    for (title, words) in [("Name the tab", "Tabs"), ("Name the new page", "Pages")] {
        let shown = draw(&queue, &now, WIDE);
        assert!(shown.contains(title) && shown.contains(words), "{shown}");
        assert_eq!(press(&mut queue, &now, &[Code::Enter]), Did::Done);
        press(&mut queue, &now, &[Code::Esc]);
    }
    assert!(draw(&queue, &now, WIDE).is_empty());
}

// [queue.answer-once] [queue.person-answers]
#[test]
fn words_that_went_out_twice_wait_for_both_replies() {
    for taken in [false, true] {
        let mut now = home([name()]);
        let mut queue = entered(&now);
        queue.paste("Pages", &now, &cx(WIDE));
        let mut later = cx(WIDE);
        let mut sent = Vec::new();
        for again in [false, true] {
            if again {
                // The daemon has said nothing for so long that the question is back.
                later.now += HIDE;
                queue.enter(From::Above, &now, &later);
            }
            let did = press_in(&mut queue, &now, &[Code::Enter], &later);
            let Did::And(Then::Ask(to)) = did else {
                panic!("no answer went out");
            };
            sent.push(to);
        }
        now.needs.clear();
        queue.changed(&now, &later);
        let lost = HomeReply::Refused {
            why: Refusal::Failed,
            say: "Vapor didn't reply.".into(),
        };
        let second = if taken { HomeReply::Done } else { lost.clone() };
        for (to, reply) in sent.iter().zip([lost, second]) {
            assert!(!drawn(queue.lines(&now, &later)).contains("Pages"));
            queue.reply_to(to, reply, &now, &later);
        }
        let shown = drawn(queue.lines(&now, &later));
        assert_eq!(
            shown.matches("Pages").count(),
            usize::from(!taken),
            "{shown}"
        );
    }
}

// [queue.answer-once] [queue.person-answers]
#[test]
fn words_that_somebody_wrote_on_stay_when_the_daemon_has_only_the_first_ones() {
    for refused_first in [false, true] {
        let mut now = home([name()]);
        let mut queue = entered(&now);
        let mut later = cx(WIDE);
        let mut sent = Vec::new();
        for words in ["Pages", " and tabs"] {
            if !sent.is_empty() {
                // The daemon has said nothing for so long that the question is back.
                later.now += HIDE;
                queue.enter(From::Above, &now, &later);
            }
            queue.paste(words, &now, &later);
            let did = press_in(&mut queue, &now, &[Code::Enter], &later);
            let Did::And(Then::Ask(to)) = did else {
                panic!("no answer went out");
            };
            sent.push(to);
        }
        now.needs.clear();
        queue.changed(&now, &later);
        // It takes one answer to a question, and its two replies come in any order.
        let refused = HomeReply::Refused {
            why: Refusal::Gone,
            say: "Already answered.".into(),
        };
        let mut replies = vec![(&sent[0], HomeReply::Done), (&sent[1], refused)];
        if refused_first {
            replies.reverse();
        }
        for (to, reply) in replies {
            queue.reply_to(to, reply, &now, &later);
        }
        let shown = drawn(queue.lines(&now, &later));
        assert_eq!(shown.matches("Pages and tabs").count(), 1, "{shown}");
    }
}

// [queue.person-answers] [queue.changed]
#[test]
fn a_late_refusal_waits_until_the_person_leaves_the_next_field() {
    let next = need("tab", "Name the tab", "What name?", Reply::Text);
    let now = home([name(), next]);
    let mut queue = entered(&now);
    queue.paste("Pages", &now, &cx(WIDE));
    let Did::And(Then::Ask(to)) = press(&mut queue, &now, &[Code::Enter]) else {
        panic!("no answer went out");
    };
    queue.paste("Ta", &now, &cx(WIDE));
    let refused = HomeReply::Refused {
        why: Refusal::Changed,
        say: "It changed.".into(),
    };
    queue.reply_to(&to, refused, &now, &cx(WIDE));
    queue.paste("bs", &now, &cx(WIDE));
    assert!(draw(&queue, &now, WIDE).contains("_  Tabs"));
    queue.leave();
    assert!(draw(&queue, &now, WIDE).contains("Pages"));
}

/// The items that this puts off.
fn put_off(screen: &mut Screen) -> Vec<String> {
    let asked = asked(screen).into_iter();
    let later = asked.filter_map(|request| match request {
        HomeRequest::Later { need } => Some(need),
        _ => None,
    });
    later.collect()
}

/// One letter after another, with this pause between them. The loop has its turn after each.
fn typed(screen: &mut Screen, text: &str, mut ms: u64, pause: u64) {
    for letter in text.chars() {
        screen.input(pressed(Code::Char(letter)), ms);
        screen.settle(ms);
        ms += pause;
    }
}

/// These words stand in the prompt.
fn in_prompt(screen: &mut Screen, words: &str) -> bool {
    let rows = screen.frame().rows.iter();
    let mut spots = rows
        .filter(|row| row.which == Which::Prompt)
        .flat_map(|row| &row.spots);
    spots.any(|spot| matches!(&spot.what, What::Words(text, _) if text.as_str() == words))
}

// [screen.letters] [queue.next]
#[test]
fn a_letter_puts_an_item_off_when_no_sentence_follows() {
    for letter in ['l', 'L'] {
        let letter = || pressed(Code::Char(letter));
        let mut screen = at_the_queue((80, 30), feed([keys(), store(), name()]));
        screen.input(letter(), 3_000);
        assert!(in_queue(screen.frame(), "Add rate limits").is_some());
        screen.settle(3_599);
        assert_eq!(put_off(&mut screen), NONE);
        assert_eq!(screen.wake_at(), Some(3_600), "nothing else wakes the loop");
        screen.settle(3_600);
        assert_eq!(put_off(&mut screen), ["keys"]);
        // Twice in a row for two of them. The second takes an answer in the person's words.
        screen.input(letter(), 5_000);
        screen.input(letter(), 5_200);
        assert!(in_queue(screen.frame(), "Rotate the signing keys").is_some());
        screen.settle(5_799);
        assert_eq!(put_off(&mut screen), NONE);
        screen.settle(5_800);
        assert_eq!(put_off(&mut screen), ["store", "name"]);
        // Another key says so before the time is over. The next item still waits for its Enter.
        screen.input(letter(), 7_000);
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 7_100), NONE);
        screen.input(letter(), 8_000);
        screen.input(pressed(Code::Right), 8_100);
        assert_eq!(put_off(&mut screen), ["store"]);
    }
}

// [screen.letters]
#[test]
fn a_sentence_that_starts_with_the_same_letter_puts_nothing_off() {
    let texts = ["Look at this", "llms", "LLM costs", "l1"];
    for size in [(40, 24), (80, 30), (156, 82), (315, 87)] {
        for text in texts {
            // The letters come in one read, at a usual pace, or as slowly as they may.
            for pause in [0, 90, 599] {
                let mut screen = at_the_queue(size, feed([keys(), store()]));
                typed(&mut screen, text, 3_000, pause);
                screen.settle(60_000);
                let what = format!("{text}, {pause} ms, {size:?}");
                assert!(in_prompt(&mut screen, text), "{what}");
                assert_eq!(put_off(&mut screen), NONE, "{what}");
                let frame = screen.frame();
                let first = in_queue(frame, "Rotate the signing keys").unwrap();
                let next = in_queue(frame, "Add rate limits");
                assert!(next.is_none_or(|next| first.1 < next.1), "{what}");
            }
        }
    }
}

// [screen.letters]
#[test]
fn what_comes_right_after_a_letter_that_acted_says_what_it_was() {
    let start = || {
        let mut screen = at_the_queue((80, 30), feed([keys(), store()]));
        typed(&mut screen, "l", 3_000, 0);
        screen
    };
    let mut screen = start();
    screen.input(Input::Paste("ook at this".into()), 3_100);
    assert!(in_prompt(&mut screen, "look at this"));
    screen.settle(9_000);
    assert_eq!(put_off(&mut screen), NONE);
    // The person corrects the first letter.
    let mut screen = start();
    screen.input(pressed(Code::Backspace), 3_100);
    typed(&mut screen, "Fix it", 3_200, 90);
    assert!(in_prompt(&mut screen, "Fix it"));
    assert_eq!(put_off(&mut screen), NONE);
    // The item goes away between two letters.
    let mut screen = start();
    screen.daemon(feed([store()]), 3_010);
    screen.settle(3_500);
    typed(&mut screen, "ook", 3_550, 10);
    screen.settle(9_000);
    assert!(in_prompt(&mut screen, "look"));
    assert_eq!(put_off(&mut screen), NONE);
    // Nobody writes a sentence with these.
    let (col, row) = place(start().frame(), "Later").unwrap();
    for other in [
        pressed(Code::Esc),
        pressed(Code::Down),
        Input::Tap { col, row },
    ] {
        let mut screen = start();
        screen.input(other, 3_100);
        assert_eq!(put_off(&mut screen), ["keys"]);
    }
}

// [screen.letters]
#[test]
fn a_letter_in_a_field_stays_a_letter() {
    let mut screen = at_the_queue((80, 30), feed([store(), keys()]));
    screen.input(pressed(Code::Right), 3_000);
    screen.input(pressed(Code::Right), 3_100);
    typed(&mut screen, "l", 3_200, 0);
    screen.settle(9_000);
    typed(&mut screen, "ocal disk", 9_000, 90);
    assert!(in_queue(screen.frame(), "local disk").is_some());
    assert_eq!(put_off(&mut screen), NONE);
}

#[test]
fn the_only_item_cannot_be_put_off() {
    let only = "Nothing else needs you.";
    let mut screen = at_the_queue((80, 30), feed([keys()]));
    typed(&mut screen, "l", 3_000, 0);
    assert!(place(screen.frame(), only).is_some());
    screen.settle(9_000);
    assert_eq!(put_off(&mut screen), NONE);
    assert!(in_queue(screen.frame(), "Rotate the signing keys").is_some());
    typed(&mut screen, "look", 10_000, 90);
    assert!(in_prompt(&mut screen, "look"));
    assert!(place(screen.frame(), only).is_none());
    // The same with the pill.
    let home = home([keys()]);
    let later = [Code::Right, Code::Right, Code::Enter];
    assert_eq!(press(&mut entered(&home), &home, &later), say(only));
}

/// A wide pane may already show the next request in the preview.
fn in_queue(frame: &Frame, words: &str) -> Option<(u16, u16)> {
    let mut rows = frame
        .rows
        .iter()
        .filter(|row| row.which == Which::Queue && row.region == crate::layout::Region::Main);
    rows.find_map(|row| {
        let spot = row.spots.iter().find(
            |spot| matches!(&spot.what, What::Words(text, _) if text.as_str().contains(words)),
        )?;
        Some((spot.x, row.y))
    })
}

/// The person writes an answer, and its question goes away. A command waits after it.
fn a_question_went_away(size: (u16, u16)) -> Screen {
    let mut screen = at_the_queue(size, feed([name(), keys()]));
    screen.input(pressed(Code::Char('a')), 2_100);
    screen.daemon(feed([keys()]), 3_000);
    let frame = screen.frame();
    assert!(in_queue(frame, "Name the new page").is_some());
    assert!(in_queue(frame, "Allow once").is_none());
    screen
}

// A phone may have no Esc, and nothing else shows the requests that wait.
// [screen.tap] [queue.first]
#[test]
fn a_question_that_went_away_closes_with_a_tap() {
    for cols in [40, 60, 80, 220] {
        // Try each part separately, including both ends of a wrapped notice.
        for words in ["Name the new page", "It no longer", "this.", "Needs you"] {
            let mut screen = a_question_went_away((cols, 30));
            let (col, row) = place(screen.frame(), "a").unwrap();
            screen.input(Input::Tap { col, row }, 4_000);
            let frame = screen.frame();
            assert!(place(frame, "a").is_some());
            let (col, row) = in_queue(frame, words).unwrap();
            screen.input(Input::Tap { col, row }, 5_000);
            let frame = screen.frame();
            assert!(
                in_queue(frame, "Name the new page").is_none(),
                "{cols} {words}"
            );
            assert!(in_queue(frame, "Allow once").is_some(), "{cols} {words}");
            assert!(
                !asked(&mut screen)
                    .iter()
                    .any(|r| matches!(r, HomeRequest::Start { .. } | HomeRequest::Answer { .. }))
            );
        }
    }
}

// [queue.first]
#[test]
fn esc_closes_a_question_that_went_away_from_the_prompt_too() {
    let mut screen = a_question_went_away((80, 30));
    let mut rows = screen.frame().rows.iter();
    let prompt = rows
        .find(|row| row.which == Which::Prompt && !row.spots.is_empty())
        .unwrap();
    let (col, row) = (prompt.spots[0].x, prompt.y);
    screen.input(Input::Tap { col, row }, 4_000);
    let frame = screen.frame();
    let writes = |row: &crate::layout::Row| row.which == Which::Prompt && row.cursor.is_some();
    assert!(frame.rows.iter().any(writes));
    assert!(
        on_screen(frame).contains("Esc"),
        "it says that Esc closes it"
    );
    assert_eq!(answered(&mut screen, pressed(Code::Esc), 5_000), NONE);
    assert!(screen.frame().rows.iter().any(writes));
    assert!(place(screen.frame(), "Allow once").is_some());
}

// [queue.changed] [screen.letters]
#[test]
fn a_late_refusal_leaves_room_for_the_prompt() {
    for width in [40, 60, 80] {
        let mut screen = at_the_queue((width, 30), feed([name()]));
        screen.input(Input::Paste("Pages".into()), 2_500);
        screen.frame();
        screen.input(pressed(Code::Enter), 3_000);
        let number = screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(n, HomeRequest::Answer { .. }) => Some(n),
                _ => None,
            })
            .unwrap();
        screen.daemon(feed([keys()]), 4_000);
        screen.resize(width, 9);
        screen.input(Input::Paste("first\nsecond\nthird".into()), 5_000);
        assert!(place(screen.frame(), "first").is_some());
        let refused = HomeReply::Refused {
            why: Refusal::Gone,
            say: "Already answered.".into(),
        };
        screen.daemon(FromDaemon::Reply(number, refused), 5_100);
        screen.input(pressed(Code::Char('s')), 5_200);
        let frame = screen.frame();
        for line in ["first", "second", "thirds"] {
            assert!(place(frame, line).is_some(), "{width} {line}");
        }
        assert!(
            frame
                .rows
                .iter()
                .any(|r| r.which == Which::Prompt && r.cursor.is_some())
        );
        assert!(
            screen.save(None).parts["queue"]
                .to_string()
                .contains("Pages")
        );
    }
}

// [queue.changed] [screen.guard]
#[test]
fn esc_waits_until_the_terminal_has_shown_how_to_close_the_answer() {
    let mut screen = at_the_queue((40, 12), feed([name()]));
    screen.input(Input::Paste("Pages".into()), 2_500);
    screen.frame();
    screen.daemon(feed([]), 3_000);
    screen.input(pressed(Code::Esc), 4_000);
    assert!(in_queue(screen.frame(), "Pages").is_some());
    screen.input(pressed(Code::Esc), 5_000);
    assert!(in_queue(screen.frame(), "Pages").is_none());
}

// [queue.changed] [screen.guard]
#[test]
fn esc_repeats_a_hidden_notice_before_dropping_the_words() {
    let mut screen = a_question_went_away((80, 30));
    screen.input(Input::Paste("\nb\nc\nd\nlast".into()), 4_000);
    // A row for the prompt, two for the headings, one for the notice, and four for the answer.
    screen.resize(80, 8);
    assert!(in_queue(screen.frame(), NOTICE).is_some());
    screen.resize(80, 7);
    assert!(in_queue(screen.frame(), NOTICE).is_none());
    assert!(in_queue(screen.frame(), "last").is_some());
    screen.input(pressed(Code::Esc), 5_000);
    let frame = screen.frame();
    let (col, row) = place(frame, NOTICE).unwrap();
    assert_eq!(frame.rows[frame.at(col, row).unwrap()].which, Which::Prompt);
    assert!(in_queue(frame, "last").is_some());
    screen.input(pressed(Code::Esc), 6_000);
    assert!(in_queue(screen.frame(), "last").is_none());
}

// [queue.changed]
#[test]
fn esc_from_the_prompt_does_not_open_the_next_answer_field() {
    let mut queue = entered(&home([name()]));
    let next = home([need("tab", "Name the tab", "What name?", Reply::Text)]);
    queue.changed(&next, &cx(WIDE));
    queue.leave();
    let prompt = Cx {
        focused: false,
        ..cx(WIDE)
    };
    assert!(queue.open());
    assert_eq!(queue.key(Key::plain(Code::Esc), &next, &prompt), Did::Done);
    assert!(!queue.open());
    queue.changed(&home([]), &prompt);
    assert!(queue.lines(&home([]), &prompt).is_empty());
}

// The feed waits while the person types. Enter can reach the daemon after the question ends.
// [queue.changed] [screen.letters]
#[test]
fn someone_who_types_without_a_pause_keeps_the_answer_to_a_question_that_ended() {
    let words = "because it is clearer";
    let next = need("tab", "Name the tab", "What should it be?", Reply::Text);
    let revised = Need {
        seen: "2".into(),
        from: "Name the tab".into(),
        ..name()
    };
    for (why, say, needs) in [
        (Refusal::Gone, "Already answered.", vec![]),
        (Refusal::Gone, "The time to answer is over.", vec![keys()]),
        (Refusal::Gone, "It was taken back.", vec![]),
        (Refusal::Gone, "The question was replaced.", vec![next]),
        (Refusal::Failed, "Vapor didn't answer.", vec![revised]),
    ] {
        for refusal_first in [true, false] {
            let mut screen = at_the_queue((80, 30), feed([name()]));
            let mut ms = 3_000;
            for (n, letter) in words.chars().enumerate() {
                ms += 150;
                screen.input(pressed(Code::Char(letter)), ms);
                if n == 5 {
                    screen.daemon(feed(needs.clone()), ms + 50);
                }
                screen.settle(ms + 100);
                screen.frame();
            }
            screen.effects();
            ms += 150;
            screen.input(pressed(Code::Enter), ms);
            let number = screen
                .effects()
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Ask(number, HomeRequest::Answer { need, seen, given }) => {
                        assert_eq!(need, "name");
                        assert_eq!(seen, "1");
                        assert_eq!(given, Given::Text(words.into()));
                        Some(number)
                    }
                    _ => None,
                });
            let refused = HomeReply::Refused {
                why,
                say: say.into(),
            };
            let refused = FromDaemon::Reply(number.unwrap(), refused);
            if refusal_first {
                screen.daemon(refused.clone(), ms + 100);
                let closed = in_queue(screen.frame(), "Esc closes this.").is_some();
                assert_eq!(closed, why == Refusal::Gone);
            }
            screen.settle(ms + 1_000);
            if !refusal_first {
                screen.daemon(refused, ms + 2_000);
            }
            let frame = screen.frame();
            assert!(
                in_queue(frame, "Name the new page").is_some(),
                "{say} {refusal_first}"
            );
            assert!(in_queue(frame, words).is_some(), "{say} {refusal_first}");
            assert!(in_queue(frame, "Esc closes this.").is_some());
            assert!(in_queue(frame, "Name the tab").is_none());
        }
    }
}

// The daemon asks for this when an update brings another form of the feed, or when an older
// release is back. Nobody has left the field.
// [screen.restart] [queue.person-answers]
#[test]
fn a_restart_of_the_screen_leaves_the_cursor_in_the_answer() {
    let mut screen = at_the_queue((80, 30), feed([name()]));
    screen.input(Input::Paste("Bec.".into()), 2_100);
    screen.input(pressed(Code::Left), 2_200);
    screen.frame();
    screen.daemon(FromDaemon::Restart, 3_000);
    assert!(screen.effects().contains(&Effect::End(Exit::Restart)));
    let saved = screen.save(None);
    let mut screen = Screen::new(screen::parts(), Some(saved), None);
    screen.resize(80, 30);
    screen.clock(NOW, 0);
    screen.frame();
    screen.daemon(feed([keys(), name()]), 3_500);
    screen.settle(4_000);
    screen.frame();
    screen.input(Input::Paste("ause it is clearer".into()), 5_000);
    screen.frame();
    screen.effects();
    screen.input(pressed(Code::Enter), 6_000);
    let mut sent = asked(&mut screen);
    sent.retain(|r| matches!(r, HomeRequest::Start { .. } | HomeRequest::Answer { .. }));
    assert!(
        matches!(sent.as_slice(), [HomeRequest::Answer { given: Given::Text(text), .. }]
            if text == "Because it is clearer."),
        "{sent:?}"
    );
}

// [screen.restart] [queue.changed]
#[test]
fn an_empty_answer_takes_text_even_before_the_new_feed_arrives() {
    for replaced in [false, true] {
        let mut screen = at_the_queue((60, 30), feed([name()]));
        let mut saved = screen.save(None);
        // A new format can leave the screen without a readable first picture.
        saved.home = None;
        let mut screen = Screen::new(screen::parts(), Some(saved), None);
        screen.resize(60, 30);
        screen.clock(NOW, 0);
        screen.input(pressed(Code::Char('A')), 100);
        screen.input(Input::Paste("bc".into()), 200);
        screen.input(pressed(Code::Left), 300);
        screen.frame();
        screen.input(pressed(Code::Enter), 800);
        let mut next = name();
        if replaced {
            next.seen = "2".into();
        }
        screen.daemon(feed([next]), 1_500);
        screen.input(pressed(Code::Char('d')), 2_000);
        assert!(place(screen.frame(), "Abdc").is_some());
        screen.input(pressed(Code::Enter), 3_000);
        let sent = asked(&mut screen);
        assert!(!sent.iter().any(|r| matches!(r, HomeRequest::Start { .. })));
        let answers = sent
            .iter()
            .filter_map(|r| match r {
                HomeRequest::Answer { seen, given, .. } => Some((seen.as_str(), given)),
                _ => None,
            })
            .collect::<Vec<_>>();
        if replaced {
            assert!(answers.is_empty());
        } else {
            assert_eq!(answers, [("1", &Given::Text("Abdc".into()))]);
        }
    }
}

// [screen.guard]
#[test]
fn a_new_item_ignores_enter_and_taps_for_a_moment() {
    for taps in [false, true] {
        let mut screen = at_the_queue((80, 30), feed([store()]));
        // Someone answered the question in its pane, and a command takes its place.
        screen.daemon(feed([keys()]), 3_000);
        let (col, row) = place(screen.frame(), "Allow once").unwrap();
        let answer = if taps {
            Input::Tap { col, row }
        } else {
            pressed(Code::Enter)
        };
        assert_eq!(answered(&mut screen, answer.clone(), 3_100), NONE);
        assert_eq!(answered(&mut screen, answer.clone(), 3_399), NONE);
        assert_eq!(answered(&mut screen, answer, 3_900), ["keys"]);
    }
}

// Only Enter has to wait, so no other key may do what it does: not in a narrow pane, not beside a
// preview or the sessions, and not while the preview shows something else.
// [screen.guard] [queue.person-answers]
#[test]
fn no_key_gets_past_the_wait_for_a_new_item() {
    let panes = [
        ((80, 30), false),
        ((156, 82), false),
        ((156, 82), true),
        ((315, 87), false),
        ((315, 87), true),
    ];
    let typed = |key: &Key| matches!(key.code, Code::Char(letter) if letter != 'y');
    for key in every_key().into_iter().filter(|key| !typed(key)) {
        for (size, points) in panes {
            let mut screen = at_the_queue(size, feed([store()]));
            screen.daemon(feed([keys(), name()]), 3_000);
            if points {
                let (col, row) = place(screen.frame(), "Name the new page").unwrap();
                let point = Input::Point { col, row };
                assert_eq!(answered(&mut screen, point, 3_050), NONE);
            }
            let what = format!("{key:?} at {size:?}, {points}");
            assert_eq!(
                answered(&mut screen, Input::Key(key), 3_100),
                NONE,
                "{what}"
            );
            let answers = answered(&mut screen, Input::Key(key), 3_900);
            let enter = usize::from(key == Key::plain(Code::Enter));
            assert_eq!(answers, ["keys"][..enter], "{what}");
        }
    }
}

// [queue.show-all] [queue.answer-once]
#[test]
fn paging_quickly_in_the_reader_does_not_steal_an_answer() {
    let step = |n: usize| format!("./step-{n}");
    let steps: Vec<_> = (0..80).map(step).collect();
    let long = Need {
        text: steps.join("\n"),
        ..keys()
    };
    for taps in [false, true] {
        let mut screen = at_the_queue((80, 30), feed([long.clone()]));
        // Enter opens the larger reader.
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        let page = on_screen(screen.frame());
        assert!(page.contains(&steps[0]) && !page.contains(&steps[79]));
        // Page to the answers without pausing on each page.
        for n in 0..20 {
            let next = if taps {
                Input::Wheel {
                    by: 20,
                    col: 5,
                    row: 0,
                }
            } else {
                pressed(Code::PageDown)
            };
            assert_eq!(answered(&mut screen, next, 4_000 + n), NONE);
        }
        let (col, row) = place(screen.frame(), "Allow once").unwrap();
        let answer = if taps {
            Input::Tap { col, row }
        } else {
            pressed(Code::Enter)
        };
        assert_eq!(answered(&mut screen, answer.clone(), 5_000), ["keys"]);
        assert_eq!(answered(&mut screen, answer, 5_005), NONE);
    }
}

// Whoever reads a request page by page gets to its answers, however small the pane is.
#[test]
fn a_long_request_can_be_answered_in_every_pane() {
    // Every third line is blank, and every third one takes several rows.
    let line = |n: usize| match n % 3 {
        0 => String::new(),
        1 => format!("./step-{n}"),
        _ => format!("./step-{n} && echo {}", "word ".repeat(n)),
    };
    let sizes = [
        (24, 9),
        (40, 20),
        (80, 24),
        (99, 82),
        (104, 39),
        (156, 82),
        (315, 87),
        (360, 93),
    ];
    for (cols, rows) in sizes {
        let text: Vec<_> = (0..usize::from(rows)).map(line).collect();
        let long = Need {
            text: text.join("\n"),
            detail: Some("What the client says about it.".into()),
            ..keys()
        };
        let mut screen = at_the_queue((cols, rows), feed([long]));
        let press = |n: u64| {
            let code = if n % 2 == 1 { Code::Enter } else { Code::Down };
            let answers = answered(&mut screen, pressed(code), 2_000 + 500 * n);
            (!answers.is_empty()).then_some((n, answers))
        };
        let (presses, answers) = (1..300).find_map(press).unwrap_or_default();
        assert_eq!(answers, ["keys"], "{cols} by {rows}");
        assert!(presses > 1, "{cols} by {rows} shows all of it at once");
    }
}

// The loop and the queue have to agree on which rows of the preview belong to a request.
// [queue.show-all]
#[test]
fn a_long_request_is_answered_while_all_of_it_stands_beside_the_list() {
    let mut home = script();
    home.needs.push(store());
    home.usage.outlook = Outlook::NotRead;
    for taps in [false, true] {
        let all = HomeEvent::All(Box::new(home.clone()));
        let mut screen = at_the_queue((219, 60), FromDaemon::Event(all));
        // What led to the request is what its session did.
        let sessions = vec!["s0".to_owned()];
        let rows = Vec::new();
        assert!(asked(&mut screen).contains(&HomeRequest::Look {
            drafts: Vec::new(),
            sessions,
            rows,
            detail: false
        }));

        let (col, row) = place(screen.frame(), "Allow once").unwrap();
        let answer = if taps {
            Input::Tap { col, row }
        } else {
            pressed(Code::Enter)
        };
        let (col, row) = place(screen.frame(), "Add rate limits").unwrap();
        let mut answered = |input: &Input, ms| answered(&mut screen, input.clone(), ms);
        // The pointer brings the other request into the preview.
        assert_eq!(answered(&Input::Point { col, row }, 3_000), NONE);
        // This one comes back first, and nobody has read it at once.
        assert_eq!(answered(&answer, 4_000), NONE);
        assert_eq!(answered(&answer, 4_300), NONE);
        assert_eq!(answered(&answer, 5_000), ["keys"]);
    }
}

// ---- Voice ----

const LISTENS: &str = r#"{"is":"listening"}"#;
const LEVEL: &str = r#"{"is":"level","level":5}"#;
const DRAFT: &str = r#"{"is":"draft","text":"settings"}"#;
const WORDS: &str = r#"{"is":"words","text":"Settings and themes."}"#;
const OVER: &str = r#"{"is":"over"}"#;

/// Somebody has pressed F2 in the field of the first item, and speaks.
fn speaking(home: &Home) -> (Queue, Voice) {
    let voice = Voice::pretend();
    let mut queue = Queue::default().with_voice(voice.clone(), true);
    queue.enter(From::Above, home, &cx(WIDE));
    assert_eq!(press(&mut queue, home, &[Code::F2]), Did::Done);
    assert_eq!(hear(&mut queue, home, &voice, &[LISTENS, DRAFT]), None);
    (queue, voice)
}

/// The voice says these lines, and the loop looks at each. What goes out by itself comes back.
fn hear(queue: &mut Queue, home: &Home, voice: &Voice, lines: &[&str]) -> Option<HomeRequest> {
    let mut sent = None;
    for line in lines {
        voice.say(line);
        queue.changed(home, &cx(WIDE));
        let wish = queue.wants(home, &cx(WIDE));
        assert!(sent.is_none() || wish.is_none(), "it goes out once");
        sent = sent.or(wish);
    }
    sent
}

fn said(need: &Need, words: &str) -> HomeRequest {
    HomeRequest::Answer {
        need: need.id.clone(),
        seen: need.seen.clone(),
        given: Given::Text(words.into()),
    }
}

fn answer_to<'a>(queue: &'a Queue, need: &Need) -> &'a str {
    queue.written.get(&version(need)).map_or("", Field::text)
}

// [queue.person-answers] [queue.answer-once]
#[test]
fn a_spoken_answer_goes_out_after_enter_and_its_last_words() {
    let home = home([name(), store()]);
    let (mut queue, voice) = speaking(&home);
    let wide = cx(WIDE);
    assert!(draw(&queue, &home, WIDE).contains("settings"));
    assert_eq!(
        answer_to(&queue, &home.needs[0]),
        "",
        "they may still change"
    );
    let head = queue.head(&home, &wide).unwrap();
    let head = drawn(head.rows(WIDE, false, true));
    assert!(head.contains("Voice") && head.contains("0:00"), "{head}");
    let keys = "Space pause · Esc cancel · ↵ send";
    assert!(foot(&queue, &home, WIDE).ends_with(keys));
    assert!(queue.is_busy(), "a restart would cut them off");

    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert_eq!(
        queue.wants(&home, &wide),
        None,
        "the last words are missing"
    );
    assert_eq!(hear(&mut queue, &home, &voice, &[WORDS]), None);
    let sent = hear(&mut queue, &home, &voice, &[OVER]);
    assert_eq!(sent, Some(said(&home.needs[0], "Settings and themes.")));
    assert!(!queue.is_busy());
    assert!(first_row(&queue, &home).contains("Add rate limits"));
}

// [queue.answer-once] [queue.changed]
#[test]
fn a_spoken_answer_never_goes_to_what_took_the_place_of_its_item() {
    let before = home([name(), store()]);
    let gone = home([store()]);
    let mut changed = before.clone();
    changed.needs[0].seen = "2".into();
    for after in [gone, changed] {
        for enter in [true, false] {
            let (mut queue, voice) = speaking(&before);
            if enter {
                press(&mut queue, &before, &[Code::Enter]);
            }
            queue.changed(&after, &cx(WIDE));
            assert_eq!(voice.now().state, State::Finishing, "nothing listens");
            let sent = hear(&mut queue, &after, &voice, &[WORDS, OVER]);
            assert_eq!(sent, None);
            let drawn = draw(&queue, &after, WIDE);
            assert!(drawn.contains("settings"), "what was read stays: {drawn}");
            assert!(drawn.contains(NOTICE), "{drawn}");
            assert!(
                after
                    .needs
                    .iter()
                    .all(|need| answer_to(&queue, need).is_empty())
            );
        }
    }
}

#[test]
fn the_last_words_go_where_they_were_spoken() {
    let home = home([name(), store(), keys()]);
    let first = &home.needs[0];
    // Without Enter they stay in the field, and the answer waits.
    let (mut queue, voice) = speaking(&home);
    press(&mut queue, &home, &[Code::Down]);
    assert_eq!(voice.now().state, State::Finishing, "nothing listens");
    assert_eq!(hear(&mut queue, &home, &voice, &[WORDS, OVER]), None);
    assert_eq!(answer_to(&queue, first), "Settings and themes.");
    // After Enter they go out, and the highlight stays where the person took it.
    let (mut queue, voice) = speaking(&home);
    press(&mut queue, &home, &[Code::Enter, Code::Down]);
    assert!(queue.is_at(&home.needs[1]));
    let sent = hear(&mut queue, &home, &voice, &[WORDS, OVER]);
    assert_eq!(sent, Some(said(first, "Settings and themes.")));
    assert!(queue.is_at(&home.needs[1]));
    // The same when the queue has lost the highlight.
    let (mut queue, voice) = speaking(&home);
    press(&mut queue, &home, &[Code::Enter]);
    queue.leave();
    let sent = hear(&mut queue, &home, &voice, &[WORDS, OVER]);
    assert_eq!(sent, Some(said(first, "Settings and themes.")));
    assert_eq!(queue.at, None);
}

// [screen.letters]
#[test]
fn what_follows_enter_is_no_part_of_a_spoken_answer() {
    let home = home([name(), store()]);
    let first = &home.needs[0];
    let (mut queue, voice) = speaking(&home);
    press(&mut queue, &home, &[Code::Enter]);
    assert_eq!(press(&mut queue, &home, &[Code::Char('x')]), Did::Pass);
    assert_eq!(queue.paste("more", &home, &cx(WIDE)), Did::Pass);
    // Nothing changes an answer that is on its way.
    let changes = [Code::Backspace, Code::Left, Code::Delete, Code::Tab];
    assert_eq!(press(&mut queue, &home, &changes), Did::Done);
    let sent = hear(&mut queue, &home, &voice, &[WORDS, OVER]);
    assert_eq!(sent, Some(said(first, "Settings and themes.")));
    // Esc is in time as long as the last words are missing.
    let (mut queue, voice) = speaking(&home);
    press(&mut queue, &home, &[Code::Enter, Code::Esc]);
    assert_eq!(hear(&mut queue, &home, &voice, &[WORDS, OVER]), None);
    assert_eq!(answer_to(&queue, first), "Settings and themes.");
    // The last words have come, and the loop has a key before it looks at them. That key was
    // meant for the item that it saw.
    for (code, did) in [
        (Code::Enter, Did::Done),
        (Code::Down, Did::Done),
        (Code::Char('x'), Did::Pass),
    ] {
        let (mut queue, voice) = speaking(&home);
        press(&mut queue, &home, &[Code::Enter]);
        voice.say(WORDS);
        voice.say(OVER);
        assert_eq!(press(&mut queue, &home, &[code]), did);
        let sent = queue.wants(&home, &cx(WIDE));
        assert_eq!(sent, Some(said(first, "Settings and themes.")));
        assert_eq!(queue.sent.len(), 1);
        assert!(queue.is_at(&home.needs[1]));
    }
}

#[test]
fn a_voice_that_stops_by_itself_sends_nothing_and_says_why() {
    let home = home([name(), store()]);
    let (mut queue, voice) = speaking(&home);
    press(&mut queue, &home, &[Code::Enter]);
    // Whichever of these the voice takes after Enter, it ends without the last words.
    let ends = [
        r#"{"is":"fetched","language":"German"}"#,
        r#"{"is":"failed","why":"lost"}"#,
    ];
    assert_eq!(hear(&mut queue, &home, &voice, &ends), None);
    assert_eq!(voice.now().state, State::Off);
    let why = |queue: &Queue| {
        let rows = queue.lines(&home, &cx(WIDE));
        rows.iter().any(|row| row.text().ends_with('.'))
    };
    assert!(why(&queue), "{}", draw(&queue, &home, WIDE));
    press(&mut queue, &home, &[Code::Left]);
    assert!(!why(&queue), "{}", draw(&queue, &home, WIDE));
}

// [queue.answer-once]
#[test]
fn send_waits_for_the_last_words_as_enter_does() {
    let reply = Reply::Several {
        answers: answers(&[("0", "Unit tests"), ("1", "Lint"), ("other", "Other…")]),
    };
    let home = home([need("checks", "Merge", "What should run?", reply), keys()]);
    let voice = Voice::pretend();
    let mut queue = Queue::default().with_voice(voice.clone(), true);
    queue.enter(From::Above, &home, &cx(WIDE));
    let other = [Code::Enter, Code::Right, Code::Right, Code::F2];
    press(&mut queue, &home, &other);
    assert_eq!(hear(&mut queue, &home, &voice, &[LISTENS, DRAFT]), None);

    assert_eq!(tap(&mut queue, &home, "Send"), Did::Done);
    assert_eq!(voice.now().state, State::Finishing);
    let sent = hear(&mut queue, &home, &voice, &[WORDS, OVER]);
    let both = "Unit tests\nSettings and themes.";
    assert_eq!(sent, Some(said(&home.needs[0], both)));

    // The voice has failed, and nobody has looked yet, so "Send" sends nothing.
    let voice = Voice::pretend();
    let mut queue = Queue::default().with_voice(voice.clone(), true);
    queue.enter(From::Above, &home, &cx(WIDE));
    press(&mut queue, &home, &other);
    assert_eq!(hear(&mut queue, &home, &voice, &[LISTENS, DRAFT]), None);
    voice.say(r#"{"is":"failed","why":"lost"}"#);
    assert_eq!(tap(&mut queue, &home, "Send"), Did::Done);
    assert_eq!(queue.wants(&home, &cx(WIDE)), None);
    assert!(queue.misheard());
}

/// Also when the highlight has gone to another item or back to the prompt, and when the words
/// come in the same moment.
// [queue.person-answers]
#[test]
fn ctrl_c_takes_back_an_answer_that_waits_for_its_last_words() {
    let ways = [None, Some(Code::Down), Some(Code::Up)];
    for (moves, first) in ways.into_iter().flat_map(|way| [(way, false), (way, true)]) {
        let voice = Voice::pretend();
        let mut parts = screen::parts();
        parts[Which::Queue as usize] = Box::new(Queue::default().with_voice(voice.clone(), true));
        let mut screen = Screen::new(parts, None, None);
        screen.resize(80, 40);
        screen.clock(NOW, 0);
        let asks = need("page", "Settings", "What is its name?", Reply::Text);
        screen.daemon(feed([asks, keys()]), 500);
        screen.input(Input::Paste("Write the notes".into()), 600);
        let mut ms = 1_000;
        let mut press = |screen: &mut Screen, key: Key| {
            screen.frame();
            screen.settle(ms);
            screen.input(Input::Key(key), ms);
            ms += 1_000;
        };
        press(&mut screen, Key::plain(Code::Down));
        press(&mut screen, Key::plain(Code::F2));
        voice.say(LISTENS);
        voice.say(DRAFT);
        screen.learned(2_500);
        press(&mut screen, Key::plain(Code::Enter));
        assert_eq!(voice.now().state, State::Finishing);
        if let Some(code) = moves {
            press(&mut screen, Key::plain(code));
        }
        let last_words = || {
            voice.say(WORDS);
            voice.say(OVER);
        };
        if first {
            last_words();
        }
        let ctrl_c = Key {
            ctrl: true,
            ..Key::plain(Code::Char('c'))
        };
        press(&mut screen, ctrl_c);
        if !first {
            last_words();
        }
        screen.learned(5_000);
        let sent = asked(&mut screen);
        let answered = |request: &HomeRequest| matches!(request, HomeRequest::Answer { .. });
        assert!(!sent.iter().any(answered), "{moves:?} {first}: {sent:?}");

        // The words are still in that item.
        match moves {
            Some(Code::Down) => press(&mut screen, Key::plain(Code::Up)),
            Some(_) => press(&mut screen, Key::plain(Code::Down)),
            None => {}
        }
        let canvas = crate::paint::Canvas::new(screen.frame(), 40, &crate::theme::Theme::default());
        let shown = canvas.grid.text();
        assert!(shown.contains("Settings and themes."), "{shown}");
        let saved = screen.saved_parts();
        assert_eq!(saved["prompt"]["field"]["text"], "Write the notes");
    }
}

/// ↓ and a tap can come together, and the tap is for what the person still sees.
// [queue.person-answers]
#[test]
fn a_tap_to_send_never_answers_the_item_after_it() {
    let reply = Reply::Several {
        answers: answers(&[("0", "Unit tests"), ("other", "Other…")]),
    };
    let home = home([need("checks", "Merge", "What should run?", reply), keys()]);
    let spoken = || {
        let voice = Voice::pretend();
        let mut queue = Queue::default().with_voice(voice.clone(), true);
        queue.enter(From::Above, &home, &cx(WIDE));
        press(&mut queue, &home, &[Code::Right, Code::F2]);
        assert_eq!(hear(&mut queue, &home, &voice, &[LISTENS, DRAFT]), None);
        let send = target(Choice::Send, &home.needs[0]);
        press(&mut queue, &home, &[Code::Down]);
        assert!(queue.is_at(&home.needs[1]));
        (queue, voice, Tap(send))
    };
    let (mut queue, _, _) = spoken();
    let enter = Tap(KEYS[2].0.into());
    assert_eq!(queue.tap_at(&enter, 0, &home, &cx(WIDE)), Did::Done);
    assert!(queue.sent.is_empty());

    let (mut queue, voice, send) = spoken();
    assert_eq!(queue.tap_at(&send, 0, &home, &cx(WIDE)), Did::Done);
    assert!(queue.sent.is_empty());
    let sent = hear(&mut queue, &home, &voice, &[WORDS, OVER]);
    assert_eq!(sent, Some(said(&home.needs[0], "Settings and themes.")));
}

// [queue.person-answers]
#[test]
fn an_enter_that_meets_a_failure_sends_no_guess() {
    let failed = r#"{"is":"failed","why":"lost"}"#;
    let home = home([name(), store()]);
    let (mut queue, voice) = speaking(&home);
    // The loop hasn't looked yet, so the person can't know.
    voice.say(failed);
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert_eq!(queue.wants(&home, &cx(WIDE)), None);
    let rows = queue.lines(&home, &cx(WIDE));
    assert!(
        rows.iter().any(|row| row.text().ends_with('.')),
        "it says why"
    );
    assert!(
        queue.misheard(),
        "the screen holds back what comes too early"
    );
    assert!(!queue.misheard(), "it says so once");
    // The next one is for what stands there.
    let guess = Did::And(Then::Ask(said(&home.needs[0], "settings")));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), guess);
}

/// macOS can ask about the microphone, and the highlight goes on before the answer.
#[test]
fn nobody_speaks_into_a_queue_without_the_highlight() {
    let home = home([name(), store()]);
    let (mut queue, voice) = speaking(&home);
    let away = Cx {
        focused: false,
        ..cx(WIDE)
    };
    queue.changed(&home, &away);
    assert_eq!(voice.now().state, State::Finishing);
    assert_eq!(hear(&mut queue, &home, &voice, &[WORDS, OVER]), None);
    assert_eq!(answer_to(&queue, &home.needs[0]), "Settings and themes.");
}

/// A pane of 24 columns leaves 22 cells for the last row.
#[test]
fn the_last_row_of_a_spoken_answer_is_never_cut() {
    let home = home([name()]);
    let (mut queue, _voice) = speaking(&home);
    for pause in [false, true] {
        if pause {
            press(&mut queue, &home, &[Code::Char(' ')]);
        }
        for width in 22..=80 {
            let foot = queue.foot(&home, &cx(width));
            let row = fit::line(foot.left, foot.right, width);
            let cells: usize = row.left.iter().chain(&row.right).map(Piece::width).sum();
            let text = row.text();
            assert!(cells + 2 <= width.into(), "{width}: {text}");
            let all = ["● Voice", "Esc", "↵"]
                .iter()
                .all(|word| text.contains(word));
            assert!(all, "{width}: {text}");
        }
    }
}

/// In a low pane the heading is out of view, and the last row says that somebody listens.
#[test]
fn a_low_pane_shows_that_the_voice_is_on() {
    let key = |code| Act::Key(Key::plain(code));
    let taps = [
        Act::Resize(34, 9),
        Act::Feed(vec![(0, 0), (2, 1)]),
        key(Code::Down),
        // Cross the two rows of answers to reach the next question.
        key(Code::Down),
        key(Code::Down),
        Act::Wait(400),
        key(Code::F2),
        Act::Hear(LISTENS),
        Act::Tap(0),
    ];
    assert_eq!(follow((80, 24), &taps), Ok(Vec::new()));
    let presses = [
        key(Code::Enter),
        Act::Feed(vec![(2, 1)]),
        Act::Wait(400),
        Act::Resize(24, 9),
        key(Code::Down),
        key(Code::Enter),
        key(Code::Down),
        key(Code::Up),
        key(Code::F2),
    ];
    assert_eq!(follow((80, 24), &presses), Ok(Vec::new()));
}

#[test]
fn f2_speaks_only_into_a_field() {
    let home = home([store(), name()]);
    let voice = Voice::pretend();
    let mut queue = Queue::default().with_voice(voice.clone(), true);
    queue.enter(From::Above, &home, &cx(WIDE));
    let ends = |queue: &Queue, words: &str| {
        let foot = foot(queue, &home, WIDE);
        assert!(foot.ends_with(&format!(" {words}")), "{foot}");
    };
    // "Redis" is an answer, and the prompt gets the key.
    assert_eq!(press(&mut queue, &home, &[Code::F2]), Did::Pass);
    ends(&queue, "↵ send");
    press(&mut queue, &home, &[Code::Right, Code::Right]);
    ends(&queue, "↵ write");
    assert_eq!(press(&mut queue, &home, &[Code::F2]), Did::Done);
    assert_eq!(voice.now().state, State::Starting);
    // Esc ends the voice first, and then it closes the field.
    press(&mut queue, &home, &[Code::Esc]);
    assert_eq!(voice.now().state, State::Off);
    assert!(!queue.is_busy() && queue.spoken.is_none());
    // A second F2 says no to a download.
    press(&mut queue, &home, &[Code::F2]);
    voice.say(r#"{"is":"missing","language":"German","megabytes":600}"#);
    assert_eq!(voice.now().state, State::Asking);
    press(&mut queue, &home, &[Code::F2]);
    assert!(!queue.is_busy() && queue.spoken.is_none());
    ends(&queue, "F2 voice · ↵ send · Esc back");
    press(&mut queue, &home, &[Code::Esc]);
    ends(&queue, "↵ write");
    // Where nothing can hear, nothing offers it.
    let mut queue = Queue::default();
    queue.enter(From::Above, &home, &cx(WIDE));
    press(&mut queue, &home, &[Code::Right, Code::Right, Code::Enter]);
    ends(&queue, "↵ send · Esc back");
    assert!(!foot(&queue, &home, WIDE).contains("F2"));
    assert_eq!(press(&mut queue, &home, &[Code::F2]), Did::Pass);
}

#[derive(Debug, Clone)]
enum Act {
    Key(Key),
    /// A line of the program that listens.
    Hear(&'static str),
    /// On one of the places in the queue that take a tap.
    Tap(usize),
    /// Over the list, or over the preview.
    Wheel(i16, u16),
    /// The pointer comes to one of those places.
    Point(usize),
    /// The items in the queue, and which version of each.
    Feed(Vec<(usize, usize)>),
    Resize(u16, u16),
    Wait(u64),
}

fn act() -> impl Strategy<Value = Act> {
    let code = prop_oneof![
        6 => Just(Code::Enter),
        6 => Just(Code::Down),
        2 => Just(Code::Up),
        2 => Just(Code::Right),
        2 => Just(Code::F2),
        1 => proptest::sample::select(vec![
            Code::Tab, Code::Left, Code::Esc, Code::PageDown, Code::PageUp, Code::Home,
            Code::End, Code::Char('a'), Code::Char('y'), Code::Char(' '), Code::Char('l'),
        ]),
    ];
    let alone = Just((false, false, false));
    let key = (
        code,
        prop_oneof![4 => alone, 1 => any::<(bool, bool, bool)>()],
    );
    let key = key.prop_map(|(code, (ctrl, alt, shift))| Key {
        code,
        ctrl,
        alt,
        shift,
    });
    // One turn, or many of them before the next frame.
    let turns = prop_oneof![-3_i16..4, -200_i16..200];
    let items = proptest::collection::vec((0_usize..5, 0_usize..4), 0..5);
    prop_oneof![
        8 => key.prop_map(Act::Key),
        4 => proptest::sample::select(vec![LISTENS, LEVEL, DRAFT, WORDS, OVER]).prop_map(Act::Hear),
        4 => (0_usize..40).prop_map(Act::Tap),
        1 => (turns, 0_u16..230).prop_map(|(by, col)| Act::Wheel(by, col)),
        2 => items.prop_map(Act::Feed),
        1 => (0_usize..40).prop_map(Act::Point),
        1 => (24_u16..230, 9_u16..70).prop_map(|(cols, rows)| Act::Resize(cols, rows)),
        6 => (0_u64..900).prop_map(Act::Wait),
    ]
}

/// Someone speaks, and goes on before the last words are there. Keys that come one by one hardly
/// ever get this far.
fn speaks() -> impl Strategy<Value = Vec<Act>> {
    let next = proptest::sample::select(vec![
        Code::Up,
        Code::Down,
        Code::Left,
        Code::Right,
        Code::Enter,
        Code::Esc,
    ]);
    let next = proptest::collection::vec(next, 1..5);
    (0_usize..40, next).prop_map(|(place, next)| {
        let key = |code| Act::Key(Key::plain(code));
        let first = [Act::Wait(400), Act::Tap(place), key(Code::F2)];
        let voice = [LISTENS, DRAFT].map(Act::Hear);
        let next = next.into_iter().map(key);
        first.into_iter().chain(voice).chain(next).collect()
    })
}

/// An item whose words and answers occur nowhere else.
fn unique(id: usize, version: usize) -> Need {
    let name = format!("{id}v{version}");
    let words = [2, 9, 40, 90, 200][(id * 2 + version) % 5];
    let word = |n: usize| format!("{name}w{n}");
    let text: Vec<_> = (0..words / 2).map(word).collect();
    let detail: Vec<_> = (words / 2..words).map(word).collect();
    let labels: Vec<_> = (0..3)
        .map(|n| (n.to_string(), format!("{name}a{n}")))
        .collect();
    let labels = labels.iter().map(|(id, label)| (&**id, &**label));
    let field = (id % 2 == 1).then_some((OTHER, "Other…"));
    let labels: Vec<_> = labels.chain(field).collect();
    let answers = answers(&labels);
    let reply = match (id + version) % 5 {
        0 | 1 => Reply::One { answers },
        2 => Reply::Several { answers },
        3 => Reply::Text,
        _ => Reply::Pane,
    };
    let kinds = [NeedKind::Question, NeedKind::Permission];
    Need {
        kind: kinds[id % 2],
        seen: version.to_string(),
        detail: Some(detail.join(" ")),
        ..need(
            &format!("n{id}"),
            "Title",
            &format!("Run {}", text.join(" ")),
            reply,
        )
    }
}

fn spots(frame: &Frame) -> impl Iterator<Item = &Spot> {
    let rows = frame.rows.iter().filter(|row| row.which == Which::Queue);
    rows.flat_map(|row| &row.spots)
}

/// The words in the queue on screen, and the names of what takes a tap.
fn on_screen(frame: &Frame) -> HashSet<String> {
    let mut all = HashSet::new();
    for spot in spots(frame) {
        all.extend(says(&spot.what).split_whitespace().map(str::to_owned));
        all.extend(spot.tap.iter().map(|tap| tap.0.clone()));
    }
    all.extend(voice_keys(frame));
    all
}

/// The keys of a voice in the last row and where they stand, as one word.
fn voice_keys(frame: &Frame) -> Option<String> {
    let mut rows = frame.rows.iter();
    let row = rows.find(|row| row.which == Which::Queue && row.key == "foot")?;
    let voice = |spot: &Spot| {
        says(&spot.what)
            .split_whitespace()
            .any(|word| word == "Voice")
    };
    row.spots.iter().any(voice).then(|| {
        let taps = row.spots.iter().filter(|spot| spot.tap.is_some());
        let place = |spot: &Spot| {
            let (x, y) = (row.margins.from, row.y);
            format!("{}@{x},{y}", says(&spot.what))
        };
        taps.map(place).collect()
    })
}

/// What the last row says that Enter does. A narrow one says only that it does something.
fn enter(frame: &Frame) -> Option<String> {
    let mut says = spots(frame).map(|spot| says(&spot.what));
    says.find_map(|says| {
        let mut words = says.split_whitespace().skip_while(|word| *word != "↵");
        words.nth(1).map(str::to_owned)
    })
}

/// The highlighted answer.
fn lit(frame: &Frame) -> Option<String> {
    let mut answers = spots(frame).filter(|spot| spot.tap.is_some());
    let lit = answers.find(|spot| matches!(spot.what, What::Words(_, Tone::On)));
    lit.map(|spot| says(&spot.what))
}

fn says(what: &What) -> String {
    match what {
        What::Words(text, _) => text.as_str().trim().to_owned(),
        What::Bar { .. }
        | What::Curve(_)
        | What::Preview(_)
        | What::Mark(_)
        | What::Switch { .. }
        | What::Keycap(_) => String::new(),
    }
}

/// What the screen asks for next. As in the loop of the program, what is on screen can call for
/// something, too.
fn next(screen: &mut Screen, asked_for: &mut VecDeque<Effect>) -> Option<Effect> {
    if asked_for.is_empty() {
        screen.frame();
        asked_for.extend(screen.effects());
    }
    asked_for.pop_front()
}

/// Follows a person through these steps, and says which items they answered. The error says which
/// rule an answer broke.
fn follow((cols, rows): (u16, u16), acts: &[Act]) -> Result<Vec<String>, String> {
    let voice = Voice::pretend();
    let mut parts = screen::parts();
    parts[Which::Queue as usize] = Box::new(Queue::default().with_voice(voice.clone(), true));
    let mut screen = Screen::new(parts, None, None);
    screen.resize(cols, rows);
    screen.clock(NOW, 0);
    let mut ms = 1_000;
    let mut queue: Vec<Need> = Vec::new();
    let mut answered = Vec::new();
    // When the person sent spoken words, and what was there then. They go out later.
    let mut spoken: Vec<(u64, HashMap<String, u64>)> = Vec::new();
    let (mut on, mut does) = (None, None::<String>);
    let mut tapped = None::<(u64, String)>;
    // When the words and controls on screen came into view.
    let mut there = HashMap::<String, u64>::new();
    let start = Act::Feed(vec![(0, 0), (1, 0)]);
    for act in std::iter::once(&start).chain(acts) {
        let pressed = |code| matches!(act, Act::Key(key) if *key == Key::plain(code));
        let open = |state| matches!(state, State::Starting | State::Listening | State::Paused);
        let was = open(voice.now().state);
        // Another key has ended the recording, and the last words are on their way.
        let comes = voice.now().state == State::Finishing;
        // What the person means: what is highlighted, or what they tap on. A tap on a key's name
        // is as good as the key.
        let enter = pressed(Code::Enter) && does.take().is_none_or(|does| does == "send");
        let mut means = on.take().filter(|_| enter);
        let field = |on: &String| ["Write an answer", "Other…", "Send"].contains(&on.as_str());
        let mut sends = enter && means.as_ref().is_none_or(field);
        // Elsewhere, Esc has nothing to do with the words that are on their way.
        let voiced = voice_keys(screen.frame());
        let mut cancels = pressed(Code::Esc) && voiced.is_some();
        match act {
            Act::Key(key) => screen.input(Input::Key(*key), ms),
            Act::Hear(line) => {
                // Nothing hears it unless the voice is on. The screen looks in any case, as it
                // does when a voice has just ended by a key.
                voice.say(line);
                screen.learned(ms);
            }
            Act::Tap(n) | Act::Point(n) => {
                let rows = screen.frame().rows.iter();
                // Tap the request controls, independently of the list disclosure.
                let rows =
                    rows.filter(|row| row.which == Which::Queue && row.key != crate::view::HEAD);
                let spots = rows.flat_map(|row| {
                    let spots = row.spots.iter().filter(|spot| spot.tap.is_some());
                    spots.map(|spot| (spot.x + spot.width / 2, row.y, says(&spot.what)))
                });
                let spots: Vec<_> = spots.collect();
                if let Some((col, row, says)) = spots.get(n % spots.len().max(1)) {
                    let (col, row) = (*col, *row);
                    let input = match act {
                        Act::Tap(_) => {
                            sends = ["↵ send", "↵", "Send"].contains(&says.as_str());
                            // Nobody aims at keys that have only just come to this place.
                            let since = voiced.as_ref().and_then(|keys| there.get(keys));
                            let stood = since.is_some_and(|since| ms >= since + 400);
                            // The second of two quick taps is part of the first one.
                            let again = tapped.replace((ms, says.clone()));
                            let again =
                                again.is_some_and(|(at, last)| ms < at + 400 && last == *says);
                            cancels = says.starts_with("Esc") && stood && !again;
                            means = Some(says.clone());
                            Input::Tap { col, row }
                        }
                        _ => Input::Point { col, row },
                    };
                    screen.input(input, ms);
                }
            }
            Act::Wheel(by, col) => screen.input(
                Input::Wheel {
                    by: *by,
                    col: *col,
                    row: 0,
                },
                ms,
            ),
            Act::Feed(items) => {
                let mut ids = HashSet::new();
                let items = items.iter().filter(|(id, _)| ids.insert(*id));
                queue = items.map(|(id, version)| unique(*id, *version)).collect();
                screen.daemon(feed(queue.clone()), ms);
            }
            Act::Resize(cols, rows) => screen.resize(*cols, *rows),
            Act::Wait(long) => {
                ms += long;
                screen.settle(ms);
            }
        }
        let is = open(voice.now().state);
        if cancels && (was || comes) || is && !was {
            // The next words have to be sent, too.
            spoken.clear();
        }
        let earlier = spoken.len();
        if sends && (was || comes) && !is {
            spoken.push((ms, there.clone()));
        }
        let mut asked_for = VecDeque::new();
        while let Some(effect) = next(&mut screen, &mut asked_for) {
            let Effect::Ask(number, HomeRequest::Answer { need, seen, given }) = effect else {
                continue;
            };
            let id: usize = need[1..].parse().unwrap();
            let own = matches!(given, Given::Text(_));
            let meant = |words: &str| match &means {
                Some(on) => on == words,
                // In a low pane, only the last row can say what is highlighted.
                None => enter,
            };
            let by_hand = match &given {
                Given::One(answer) => meant(&format!("{id}v{seen}a{answer}")),
                Given::Several(_) => meant("Send"),
                Given::Text(_) | Given::WithText { .. } => sends,
            };
            if !by_hand && !(own && !spoken.is_empty()) {
                return Err(format!(
                    "{act:?} answered {given:?}, and it meant {means:?}"
                ));
            }
            let here = by_hand.then(|| (ms, there.clone()));
            // Any page identifies the request. In a low pane its controls
            // can be the only visible part of this version.
            let word = format!("{id}v{seen}w");
            let its = format!(" {need} {seen}");
            let stood = |(ms, there): &(u64, HashMap<String, u64>)| {
                let mut open = there
                    .iter()
                    .filter(|(on, _)| on.starts_with(&word) || on.ends_with(&its));
                open.any(|(_, since)| *ms >= since + 400)
            };
            if !here.iter().chain(&spoken).any(stood) {
                return Err(format!("{need} had only just come"));
            }
            // One Enter is good for one answer.
            spoken.truncate(if by_hand { earlier } else { 0 });
            answered.push(need.clone());
            let labels = match given {
                Given::One(answer) => vec![answer],
                Given::Several(answers) => answers,
                Given::WithText { .. } => {
                    return Err("a mailbox must receive one written answer".into());
                }
                Given::Text(text) if text.trim().is_empty() => return Err("no answer".into()),
                Given::Text(_) => Vec::new(),
            };
            for label in labels {
                let label = format!("{id}v{seen}a{label}");
                if !there.contains_key(&label) {
                    return Err(format!("{label} was not on screen"));
                }
            }
            // The screen can hold an update during input. Only the version
            // on screen can be sent, and the daemon refuses it if it changed.
            let refused = HomeReply::Refused {
                why: Refusal::Changed,
                say: "It changed.".into(),
            };
            let current = queue
                .iter()
                .any(|item| item.id == need && item.seen == seen);
            match (current, number % 3) {
                (true, 0) => {
                    queue.retain(|item| item.id != need);
                    screen.daemon(FromDaemon::Reply(number, HomeReply::Done), ms);
                    screen.daemon(feed(queue.clone()), ms);
                }
                (false, _) | (_, 1) => screen.daemon(FromDaemon::Reply(number, refused), ms),
                _ => {}
            }
        }
        let now = on_screen(screen.frame());
        (on, does) = (lit(screen.frame()), self::enter(screen.frame()));
        let mut spots = screen.frame().rows.iter().flat_map(|row| &row.spots);
        let sign = |what: &What| match what {
            What::Words(text, _) => text.as_str().split_whitespace().any(|w| w == "Voice"),
            What::Bar { .. }
            | What::Curve(_)
            | What::Preview(_)
            | What::Mark(_)
            | What::Switch { .. }
            | What::Keycap(_) => false,
        };
        if open(voice.now().state) && !spots.any(|spot| sign(&spot.what)) {
            let rows = screen.frame().rows.iter().map(|row| format!("{row:?}"));
            let rows: Vec<_> = rows.collect();
            return Err(format!(
                "nobody sees that it listens after {act:?} in\n{}",
                rows.join("\n")
            ));
        }
        let since = |word: String| {
            let at = there.get(&word).copied().unwrap_or(ms);
            (word, at)
        };
        there = now.into_iter().map(since).collect();
    }
    Ok(answered)
}

/// Only Enter or a tap sends an answer, for the version the person saw
/// and the choice they made.
// [queue.person-answers] [queue.show-all]
#[test]
fn only_what_was_on_screen_is_answered() {
    walk(64);
}

/// So that a rare order of events doesn't wait for somebody else's check.
#[test]
#[ignore = "It takes too long in a debug build. The speed test's build runs it."]
fn only_what_was_on_screen_is_answered_in_thousands_of_walks() {
    walk(3_000);
}

/// Enter ends a voice that has only just started without a word from its program. The answer goes
/// out when the screen looks next, and another key can come before that.
// [queue.show-all] [queue.answer-once]
#[test]
fn an_answer_counts_from_the_enter_that_was_pressed_for_it() {
    let key = |code| Act::Key(Key::plain(code));
    let ctrl = Act::Key(Key {
        ctrl: true,
        ..Key::plain(Code::Enter)
    });
    let until = |wait, last: &[Act]| {
        let first = [
            Act::Feed(vec![(1, 0)]),
            key(Code::Down),
            Act::Wait(400),
            Act::Feed(vec![(2, 1)]),
            Act::Wait(wait),
            // An item that takes the place by itself has its field closed.
            key(Code::Enter),
            key(Code::F2),
            Act::Hear(DRAFT),
            key(Code::Enter),
        ];
        follow((80, 24), &[&first[..], last].concat())
    };
    let once = Ok(vec!["n2".to_owned()]);
    assert_eq!(until(400, &[ctrl, key(Code::Enter)]), once);
    assert_eq!(until(400, &[Act::Hear(OVER), key(Code::Enter)]), once);
    // Nobody can have read the request yet, so none of these keys is for it.
    assert_eq!(until(300, &[Act::Wait(900)]), Ok(Vec::new()));
}

/// With the mouse, too, only "send" sends what somebody said.
// [queue.person-answers] [queue.answer-once]
#[test]
fn a_tap_on_send_sends_spoken_words_and_no_other_tap_does() {
    let key = |code| Act::Key(Key::plain(code));
    let tapped = |place| {
        let acts = [
            Act::Feed(vec![(1, 0), (0, 3)]),
            Act::Wait(16),
            Act::Wait(384),
            Act::Tap(0),
            key(Code::Down),
            key(Code::F2),
            Act::Wait(400),
            Act::Hear(DRAFT),
            Act::Tap(place),
            key(Code::Down),
        ];
        follow((315, 50), &acts)
    };
    // A walk came upon it. Of these eight places, 36 is the fifth.
    assert_eq!(tapped(36), Ok(vec!["n0".to_owned()]));
    for place in [0, 1, 2, 3, 5, 6, 7] {
        assert_eq!(tapped(place), Ok(Vec::new()), "place {place}");
    }
}

/// The time and the meter of a recording change all the time, and a tap on a key beside them
/// counts.
// [screen.tap]
#[test]
fn a_tap_on_send_counts_while_the_meter_moves() {
    let key = |code| Act::Key(Key::plain(code));
    let meter = (0..8).flat_map(|_| [Act::Wait(100), Act::Hear(LEVEL)]);
    let sent = |place| {
        let mut acts = vec![
            Act::Feed(vec![(0, 3)]),
            key(Code::Down),
            key(Code::F2),
            Act::Hear(LISTENS),
            Act::Hear(DRAFT),
        ];
        acts.extend(meter.clone());
        acts.extend([Act::Tap(place), Act::Hear(WORDS), Act::Hear(OVER)]);
        follow((315, 50), &acts) == Ok(vec!["n0".to_owned()])
    };
    assert_eq!((0..8).filter(|place| sent(*place)).count(), 1);
}

/// Walks that look wrong at first.
// [queue.show-all] [queue.answer-once]
#[test]
fn a_spoken_answer_stays_with_the_request_visible_at_confirmation() {
    let key = |code| Act::Key(Key::plain(code));
    let once = Ok(vec!["n0".to_owned()]);
    // Another key ends the recording, and Enter comes before the last words.
    let ended = [
        Act::Resize(219, 27),
        Act::Feed(vec![(0, 3)]),
        key(Code::Down),
        key(Code::F2),
        Act::Hear(LISTENS),
        Act::Wait(400),
        Act::Key(Key {
            alt: true,
            ..Key::plain(Code::Enter)
        }),
        key(Code::Enter),
        Act::Hear(WORDS),
        Act::Hear(OVER),
    ];
    assert_eq!(follow((80, 24), &ended), once);
    // The low pane fits the request and both rows of actions without blank padding.
    let low = [
        Act::Resize(38, 9),
        Act::Feed(vec![(0, 0)]),
        Act::Wait(400),
        Act::Tap(0),
    ];
    assert_eq!(follow((80, 24), &low), once);
    // The pane gets lower while somebody speaks. Enter waits for the last words.
    let lower = [
        Act::Feed(vec![(0, 3)]),
        key(Code::Down),
        key(Code::Enter),
        key(Code::F2),
        Act::Hear(DRAFT),
        Act::Resize(24, 9),
        Act::Wait(400),
        key(Code::Enter),
        key(Code::Down),
    ];
    assert_eq!(follow((160, 50), &lower), once);
    // The last words are on their way. "Esc cancel" gets under a tap in the same moment, so the
    // tap was about what stood there before, and the answer goes out.
    let moved = [
        Act::Feed(vec![(2, 1)]),
        key(Code::Down),
        key(Code::F2),
        Act::Hear(LISTENS),
        Act::Hear(DRAFT),
        Act::Wait(400),
        key(Code::Enter),
        Act::Wait(400),
        Act::Resize(80, 13),
        Act::Tap(3),
        Act::Hear(WORDS),
        Act::Hear(OVER),
    ];
    let sent = Ok(vec!["n2".to_owned()]);
    assert_eq!(follow((80, 24), &moved), sent);
    // Once the row has stood there for a moment, the same tap takes the answer back.
    let stood = moved.iter().flat_map(|act| {
        let wait = matches!(act, Act::Resize(..)).then_some(Act::Wait(400));
        std::iter::once(act.clone()).chain(wait)
    });
    let stood: Vec<_> = stood.collect();
    assert_eq!(follow((80, 24), &stood), Ok(Vec::new()));
    // The first of two quick taps came too early, and the second is a part of it.
    let twice = moved.iter().flat_map(|act| match act {
        Act::Tap(n) => vec![Act::Wait(200), Act::Tap(*n), Act::Wait(200), Act::Tap(*n)],
        act => vec![act.clone()],
    });
    let twice: Vec<_> = twice.collect();
    assert_eq!(follow((80, 24), &twice), sent);
}

fn walk(cases: u32) {
    let config = ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    proptest!(config, |(
        size in proptest::sample::select(vec![(80, 24), (160, 50)]),
        acts in proptest::collection::vec(
            prop_oneof![19 => act().prop_map(|act| vec![act]), 1 => speaks()],
            1..60,
        ),
    )| {
        let acts = acts.concat();
        let followed = follow(size, &acts).map(drop);
        prop_assert_eq!(followed.map_err(|why| format!("{why}, {size:?}, after {acts:?}")), Ok(()));
    });
}

/// The voice for the field of this item, with a draft.
fn speaking_to(home: &Home, answers: usize) -> (Queue, Voice) {
    let voice = Voice::pretend();
    let mut queue = Queue::default().with_voice(voice.clone(), true);
    queue.enter(From::Above, home, &cx(WIDE));
    press(&mut queue, home, &vec![Code::Right; answers]);
    press(&mut queue, home, &[Code::F2]);
    assert_eq!(hear(&mut queue, home, &voice, &[LISTENS, DRAFT]), None);
    (queue, voice)
}

fn back_during_dictation() -> (Home, Queue, Voice) {
    let home = home([store(), keys()]);
    let (mut queue, voice) = speaking_to(&home, 2);
    assert_eq!(tap(&mut queue, &home, "Rotate the signing keys"), Did::Done);
    assert_eq!(tap(&mut queue, &home, "Add rate limits"), Did::Done);
    assert_eq!(voice.now().state, State::Finishing);
    let shown = draw(&queue, &home, WIDE);
    assert!(
        shown.contains("[Other…]") && !shown.contains("Send"),
        "{shown}"
    );
    (home, queue, voice)
}

// [queue.next] [queue.person-answers] A draft can have the highlight
// before its last words arrive and Send becomes available.
#[test]
fn returning_to_other_while_dictation_finishes_opens_the_draft() {
    let (home, mut queue, voice) = back_during_dictation();
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert_eq!(hear(&mut queue, &home, &voice, &[WORDS, OVER]), None);
    assert!(draw(&queue, &home, WIDE).contains("[Other…]   Send"));
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        answer("store", Given::Text("Settings and themes.".into()))
    );
}

// [queue.person-answers] The recognizer can retract its guess between
// drawing Other and handling the Enter meant to open it.
#[test]
fn returning_to_other_keeps_the_field_when_dictation_ends_without_words() {
    let (home, mut queue, voice) = back_during_dictation();
    voice.say(r#"{"is":"words","text":""}"#);
    voice.say(OVER);
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert_eq!(answer_to(&queue, &home.needs[0]), "");
    assert!(!draw(&queue, &home, WIDE).contains("Send"));
    assert_eq!(queue.paste("SQLite", &home, &cx(WIDE)), Did::Done);
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        answer("store", Given::Text("SQLite".into()))
    );
}

// [queue.person-answers] A deliberate selection takes precedence even
// if the recognizer clears its text as the person answers.
#[test]
fn returning_to_other_allows_a_choice_before_dictation_ends() {
    let (home, mut queue, voice) = back_during_dictation();
    press(&mut queue, &home, &[Code::Left]);
    voice.say(r#"{"is":"words","text":""}"#);
    voice.say(OVER);
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        answer("store", Given::One("1".into()))
    );
}

/// Someone who speaks and then moves to another answer means that one, also while the last words
/// are on their way.
// [queue.person-answers]
#[test]
fn enter_on_another_answer_sends_that_answer_and_not_the_words() {
    let reply = Reply::One {
        answers: answers(&[("yes", "Yes"), ("no", "No"), ("other", "Other…")]),
    };
    let home = home([need("go", "Go on", "Go on with it?", reply)]);
    let (mut queue, voice) = speaking_to(&home, 2);
    press(&mut queue, &home, &[Code::Up, Code::Left]);
    assert_eq!(voice.now().state, State::Finishing);
    assert_eq!(foot(&queue, &home, WIDE), "Question · No  ↵ send");
    let no = answer("go", Given::One("no".into()));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), no);
    assert_eq!(hear(&mut queue, &home, &voice, &[WORDS, OVER]), None);
}

/// Outside the field, Enter opens it again. The last row says so.
// [queue.person-answers]
#[test]
fn enter_outside_the_field_opens_it_and_sends_nothing() {
    let reply = Reply::One {
        answers: answers(&[("yes", "Yes"), ("other", "Other…")]),
    };
    let home = home([need("go", "Go on", "Go on with it?", reply)]);
    let (mut queue, voice) = speaking_to(&home, 1);
    press(&mut queue, &home, &[Code::Up]);
    assert_eq!(voice.now().state, State::Finishing);
    let last = foot(&queue, &home, WIDE);
    assert_eq!(last, "Question · Your own words  ↵ write");
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), Did::Done);
    assert!(foot(&queue, &home, WIDE).contains("↵ send"));
    assert_eq!(hear(&mut queue, &home, &voice, &[WORDS, OVER]), None);
    let sent = Did::And(Then::Ask(said(&home.needs[0], "Settings and themes.")));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), sent);
}

/// "Send" is about the words from wherever the highlight is.
// [queue.answer-once]
#[test]
fn a_tap_on_send_waits_for_the_last_words_from_another_answer() {
    let reply = Reply::Several {
        answers: answers(&[("0", "Unit tests"), ("other", "Other…")]),
    };
    let home = home([need("checks", "Merge", "What should run?", reply)]);
    let (mut queue, voice) = speaking_to(&home, 1);
    press(&mut queue, &home, &[Code::Up, Code::Left]);
    assert_eq!(foot(&queue, &home, WIDE), "Question · Unit tests  ↵ choose");
    assert_eq!(tap(&mut queue, &home, "Send"), Did::Done);
    let sent = hear(&mut queue, &home, &voice, &[WORDS, OVER]);
    assert_eq!(sent, Some(said(&home.needs[0], "Settings and themes.")));
}

// [queue.show-all] [queue.answer-once]
#[test]
fn a_spoken_answer_waits_for_the_last_words_when_the_request_scrolls() {
    let reply = Reply::One {
        answers: answers(&[("yes", "Yes"), ("no", "No"), ("other", "Other…")]),
    };
    let steps = "Stop it.\nMove it.\nStart it.\nLook at it.\nTell Ana.";
    let home = home([need("go", "Go on", steps, reply)]);
    let (mut queue, voice) = speaking_to(&home, 2);
    let low = Cx {
        rows: 6,
        ..cx(WIDE)
    };
    assert!(drawn(queue.lines(&home, &low)).contains("Next"));
    assert_eq!(press_in(&mut queue, &home, &[Code::Enter], &low), Did::Done);
    assert!(queue.sent.is_empty());
    assert_eq!(voice.now().state, State::Finishing);
    let sent = hear(&mut queue, &home, &voice, &[WORDS, OVER]);
    assert_eq!(sent, Some(said(&home.needs[0], "Settings and themes.")));
    assert_eq!(queue.sent.len(), 1);
}

fn mission_choices() -> Reply {
    Reply::One {
        answers: answers(&[("0", "Archive"), ("1", "Keep paused")]),
    }
}

fn finished_mission(result: &str) -> Need {
    Need {
        kind: NeedKind::MissionResult,
        client: None,
        session: None,
        mission: Some("m-done".into()),
        ..need(
            "n-done",
            "Verify DNS",
            &format!("Mission finished\n{result}"),
            mission_choices(),
        )
    }
}

// [missions.stop] In the queue a long, dated report should not bury
// a repair accepted since the report was written.
#[test]
fn mission_result_shows_current_ownership_before_a_long_report() {
    let mut result = finished_mission("");
    result.from = "Audit upload recovery across account and network changes".into();
    result.text = format!(
        "{}\n{}",
        vapor_core::missions::stop::COMPLETION_TITLE,
        "The audit examined the upload. ".repeat(50)
    );
    result.detail = Some(
        "Current findings · 3 unassigned, 15 open · 2 P0, 16 P1 pending\nOwner m-fix · working\n4 deferred, 2 verified".into(),
    );
    for cols in [40, 60, 80, 122, 219] {
        let mut screen = at_the_queue((cols, 27), feed([result.clone()]));
        let frame = screen.frame();
        let text = spots(frame)
            .map(|s| says(&s.what))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(place(frame, "Brief complete").is_some(), "{cols}: {text}");
        assert!(text.contains("3 unassigned"), "{cols}: {text}");
        assert!(text.contains("2 P0"), "{cols}: {text}");
        let owner = text.find("Owner m-fix · working");
        let report = text.find("The audit examined");
        assert!(
            owner.is_some_and(|a| report.is_none_or(|b| a < b)),
            "{cols}: {text}"
        );
    }
}

// [missions.stop] [queue.changed] Preserve a different snapshot, even for the same notice.
#[test]
fn the_result_shows_matching_counts_once_and_preserves_a_different_snapshot() {
    use vapor_core::missions::stop::COMPLETION_TITLE;
    let mut result = finished_mission("");
    let counts = "2 unassigned, 2 verified";
    result.text = format!("{COMPLETION_TITLE}\nFindings at completion · {counts}\nNo rollout.");
    let mut shown = |current: &str| {
        result.detail = Some(format!("Current findings · {current}"));
        let mut rows = details(&result, WIDE.into(), Tone::Dim);
        rows.extend(request_rows(&result, WIDE.into()));
        let text = drawn(rows);
        assert!(text.contains("No rollout."), "{text}");
        text
    };
    let same = shown(counts);
    assert_eq!(same.matches("2 unassigned").count(), 1, "{same}");
    assert!(same.contains("Current findings"));
    let older = shown("2 unassigned\n2 verified\nDetails · vapor mission show m-done");
    assert!(!older.contains("Findings at completion"), "{older}");
    let more = shown("2 unassigned, 2 verified\n1 deferred");
    assert!(more.contains("Findings at completion"), "{more}");
    let updated = shown("1 unassigned, 3 verified");
    assert!(updated.contains("Current findings · 1 unassigned, 3 verified"));
    assert!(updated.contains("Findings at completion · 2 unassigned, 2 verified"));
}

// [missions.stop] A repair can finish with a link back to the original report.
#[test]
fn a_linked_report_keeps_the_link_without_repeating_matching_counts() {
    use vapor_core::missions::stop::COMPLETION_TITLE;
    let mut result = sample::mission_result().needs.remove(0);
    let link = "Report m-source · brief complete";
    let mut body = |then: &str, current: &str| {
        result.text =
            format!("{COMPLETION_TITLE}\nFindings at completion · {then}\nKept the limit.");
        result.detail = Some(format!("Current findings · {current}"));
        result_body(&result).unwrap().to_owned()
    };
    let same = body("1 verified", &format!("1 verified\n{link}"));
    assert_eq!(same, "Kept the limit.");
    let pending = format!("1 unassigned · 1 P1 pending\n{link}\n1 verified");
    let then = "1 unassigned, 1 verified · 1 P1 pending";
    assert_eq!(body(then, &pending), "Kept the limit.");
    let escalated = pending.replace("P1", "P0");
    assert!(body(then, &escalated).contains("Findings at completion"));
    let linked = format!("1 unassigned\n{link}\nOwner m-fix · working\n1 verified");
    assert_eq!(body("1 unassigned, 1 verified", &linked), "Kept the limit.");
    assert!(body("1 unassigned", &linked).contains("Findings at completion"));
    assert!(body("2 verified", &linked).contains("Findings at completion"));
    let detail = drawn(details(&result, WIDE.into(), Tone::Dim));
    assert!(detail.contains(link) && detail.contains("Owner m-fix · working"));
}

// [missions.chat] [queue.first] [screen.widths] [screen.tap]
#[test]
fn a_finished_mission_distinguishes_a_later_idle_chat_from_the_result() {
    let mut home = sample::busy();
    let mission = &mut home.missions[0];
    mission.state = vapor_proto::home::MissionState::Done;
    mission.next_check = None;
    let chat = mission.chat.clone().unwrap();
    let mut result = finished_mission("The records match.");
    result.mission = Some(mission.id.clone());
    result.since = NOW - 13 * 3600;
    home.needs = vec![result.clone()];
    let pos = home.sessions.iter().position(|s| s.id == chat).unwrap();
    let queue = entered(&home);
    home.sessions[pos].updated = result.since;
    assert!(!draw(&queue, &home, WIDE).contains("Chat idle"));
    home.sessions[pos].updated = NOW - 60;
    for cols in [40, 60, 80, 122] {
        let all = FromDaemon::Event(HomeEvent::All(Box::new(home.clone())));
        let mut screen = at_the_queue((cols, 30), all);
        let frame = screen.frame();
        for words in ["Chat idle", "13h", "The records match."] {
            assert!(
                place(frame, words).is_some(),
                "{cols}: {words} in {:?}",
                on_screen(frame)
            );
        }
        let (col, row) = place(frame, "Open mission").unwrap();
        screen.input(Input::Tap { col, row }, 3_000);
        let frame = screen.frame();
        assert_eq!(frame.rows[frame.target().unwrap()].key, home.missions[0].id);
        assert!(!asked(&mut screen).iter().any(|request| matches!(
            request,
            HomeRequest::Open { .. } | HomeRequest::Answer { .. }
        )));
    }
    // [missions.stop] A later chat does not replace the verdict when
    // current findings push the dated explanation out of view.
    home.needs[0].detail = Some("Current findings · 1 open · 1 P1 pending".into());
    for cols in [40, 80, 122] {
        let all = FromDaemon::Event(HomeEvent::All(Box::new(home.clone())));
        let mut screen = at_the_queue((cols, 30), all);
        let frame = screen.frame();
        for words in ["Brief complete", "13h"] {
            assert!(place(frame, words).is_some(), "{cols}: {words}");
        }
        let text = spots(frame)
            .map(|spot| says(&spot.what))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            text.contains("Current findings · 1 open · 1 P1 pending"),
            "{cols}: {text}"
        );
        if cols >= 80 {
            assert!(place(frame, "Chat idle").is_some());
        }
    }
    home.sessions[pos].state = SessionState::Working;
    assert!(!draw(&queue, &home, WIDE).contains("Chat idle"));
    home.sessions[pos].state = SessionState::Done;
    home.missions[0].chat = None;
    assert!(!draw(&queue, &home, WIDE).contains("Chat idle"));
}

// [queue.unsure] [queue.changed] [screen.widths]
#[test]
fn a_dialog_and_a_result_are_not_two_questions() {
    let dialog = Need {
        kind: NeedKind::CheckSession,
        mission: Some("m-build".into()),
        ..need(
            "dialog",
            "w1 · Build · Test",
            vapor_proto::CLIENT_DIALOG,
            Reply::Pane,
        )
    };
    let result = finished_mission("DNS verified.");
    for width in [PHONE, 56, WIDE, 118] {
        let mut home = home([dialog.clone(), result.clone()]);
        let mut queue = entered(&home);
        let heading_before = heading(&queue, &home, width);
        assert!(
            !heading_before.contains("ask") && !heading_before.contains("question"),
            "{heading_before}"
        );
        if width >= WIDE {
            assert!(
                heading_before.contains("1 prompt · 1 result"),
                "{heading_before}"
            );
        }
        let drawn = draw(&queue, &home, width);
        assert!(drawn.contains("▣ w1 · Build"), "{drawn}");
        assert!(stops(&home.needs[0]));
        assert!(!stops(&home.needs[1]));
        let open = ask(HomeRequest::Open {
            session: "dialog-session".into(),
            from: None,
            need: Some("dialog".into()),
        });
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &cx(width)),
            open
        );

        // The same worker supplies a live form, then withdraws it.
        home.needs[0] = Need {
            id: dialog.id.clone(),
            seen: "question-1".into(),
            session: dialog.session.clone(),
            mission: dialog.mission.clone(),
            from: dialog.from.clone(),
            ..store()
        };
        queue.changed(&home, &cx(width));
        let live = draw(&queue, &home, width);
        assert!(live.contains("? w1 · Build"), "{live}");
        assert!(live.contains("Redis"), "{live}");
        home.needs.remove(0);
        queue.changed(&home, &cx(width));
        let after = draw(&queue, &home, width);
        assert!(
            after.contains("○ Verify DNS") && !after.contains("Redis"),
            "{after}"
        );
    }
}

// [queue.first] [screen.widths]
#[test]
fn the_worker_and_mission_share_a_heading_before_the_task_wraps() {
    let home = home([Need {
        kind: NeedKind::CheckSession,
        mission: Some("m-docs".into()),
        ..need(
            "dialog",
            "w11 · Index the docs · Fix the release log",
            vapor_proto::CLIENT_DIALOG,
            Reply::Pane,
        )
    }]);
    let queue = entered(&home);
    let narrow = draw(&queue, &home, PHONE);
    assert!(narrow.contains("▣ w11 · Index the docs |"), "{narrow}");
    assert!(narrow.contains("Fix the release log"), "{narrow}");
    let wide = draw(&queue, &home, WIDE);
    assert!(wide.contains(&home.needs[0].from), "{wide}");
}

// [queue.first] [missions.list] [screen.tap] [screen.widths]
#[test]
fn a_mission_question_opens_its_own_details_without_starting_a_chat() {
    for cols in [40, 60, 80, 92, 122, 218, 219] {
        let mut home = sample::busy();
        // Include an archived row and a list that has too little room for every mission.
        let mission = if cols == 80 {
            home.missions.last_mut().unwrap()
        } else {
            &mut home.missions[3]
        };
        mission.chat = None;
        mission.brief = "Check the weekly report.".into();
        let id = mission.id.clone();
        home.needs = vec![Need {
            client: None,
            session: None,
            mission: Some(id.clone()),
            text: if cols == 40 {
                "Which store should hold the counters?\n".repeat(8)
            } else {
                store().text
            },
            ..store()
        }];
        let all = FromDaemon::Event(HomeEvent::All(Box::new(home)));
        let mut screen = at_the_queue((cols, 30), all);
        let (col, row) = place(screen.frame(), "Open mission").expect("mission action");
        if matches!(cols, 40 | 80 | 218) {
            screen.input(Input::Tap { col, row }, 3_000);
        } else {
            for n in 0..4 {
                screen.input(pressed(Code::Right), 3_000 + n * 500);
                screen.frame();
            }
            screen.input(pressed(Code::Enter), 5_000);
        }
        let frame = screen.frame();
        assert_eq!(frame.rows[frame.target().unwrap()].key, id);
        assert!(place(frame, "Check the weekly report.").is_some(), "{cols}");
        assert!(!asked(&mut screen).iter().any(|request| matches!(
            request,
            HomeRequest::Open { .. } | HomeRequest::Answer { .. }
        )));
    }
}

#[test]
fn a_workers_question_opens_the_session_that_asked() {
    let mut home = home([Need {
        mission: Some("m0".into()),
        ..store()
    }]);
    home.missions = sample::busy().missions;
    let mut queue = entered(&home);
    let open = ask(HomeRequest::Open {
        session: "store-session".into(),
        from: None,
        need: Some("store".into()),
    });
    assert_eq!(tap(&mut queue, &home, "Open"), open);
}

// [sessions.open]
#[test]
fn an_ended_session_without_a_conversation_starts_again_from_its_question() {
    let mut home = sample::busy();
    let choice = home.choices.default.clone();
    home.needs = vec![store()];
    let all = FromDaemon::Event(HomeEvent::All(Box::new(home)));
    let mut screen = at_the_queue((80, 30), all);
    let (col, row) = place(screen.frame(), "Open").unwrap();
    screen.input(Input::Tap { col, row }, 3_000);
    let opens = screen
        .effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(number, HomeRequest::Open { need, .. }) => Some((number, need)),
            _ => None,
        });
    let (number, need) = opens.unwrap();
    assert_eq!(need.as_deref(), Some("store"));
    let prompt = "Add rate limits".into();
    let draft = HomeReply::Draft { prompt, choice };
    screen.daemon(FromDaemon::Reply(number, draft), 4_000);
    screen.frame();
    screen.input(pressed(Code::Enter), 5_000);
    // It keeps the permissions of the session that ended.
    let sent = asked(&mut screen);
    assert!(
        matches!(&sent[..], [HomeRequest::Start { from: Some(id), .. }] if id == "store-session"),
        "{sent:?}"
    );
}

#[test]
fn a_mission_question_cannot_open_a_missing_mission_or_send_an_answer_instead() {
    let mut home = home([Need {
        session: None,
        mission: Some("m-gone".into()),
        ..store()
    }]);
    home.missions = sample::busy().missions;
    home.missions[0].id = "m-gone".into();
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Right; 4]);
    home.missions.remove(0);
    queue.changed(&home, &cx(WIDE));
    assert!(!draw(&queue, &home, WIDE).contains("Open"));
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        Did::And(Then::Say(CHOOSE.into()))
    );
}

// [queue.first] [screen.widths] [queue.changed]
#[test]
fn the_selected_request_uses_spare_rows_above_usage() {
    let mut home = sample::busy();
    let report = (1..=8)
        .map(|n| format!("Report line {n}\n"))
        .collect::<String>();
    let title = vapor_core::missions::stop::COMPLETION_TITLE;
    home.needs = vec![
        Need {
            text: format!("{title}\n{report}"),
            ..finished_mission("")
        },
        store(),
    ];
    home.missions[0].id = "m-done".into();
    for cols in [40, 60, 80, 122, 180] {
        let event = |home: Home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
        let mut screen = at_the_queue((cols, 52), event(home.clone()));
        let frame = screen.frame();
        assert!(in_queue(frame, "Report line 8").is_some(), "{cols}");
        assert!(in_queue(frame, "Open mission").is_some(), "{cols}");
        assert!(in_queue(frame, "Show actions").is_none(), "{cols}");
        assert!(in_queue(frame, "Archive").is_some(), "{cols}");
        assert_eq!(lit(frame), None, "{cols}");
        assert!(place(frame, "Usage").is_some(), "{cols}");
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        assert!(in_queue(screen.frame(), "Archive").is_some(), "{cols}");
        let mut changed = home.clone();
        changed.version += 1;
        changed.needs[0].seen = "2".into();
        changed.needs[0].text = "Revised report".into();
        screen.daemon(event(changed), 4_000);
        let frame = screen.frame();
        assert!(in_queue(frame, "Report line").is_none());
        assert!(in_queue(frame, "Revised report").is_some());
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_100), NONE);
    }
}

// [queue.first] Expanding a request keeps the other visible requests on screen.
#[test]
fn a_tall_request_keeps_the_other_requests_in_view() {
    let mut home = sample::busy();
    home.needs = vec![keys()];
    for n in 1..=6 {
        let name = format!("Request {n}");
        home.needs
            .push(need(&name, &name, "Continue?", Reply::Pane));
    }
    for rows in [3, 100] {
        home.needs[0].text = "Next line\n".repeat(rows);
        let mut screen = at_the_queue(
            (80, 80),
            FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))),
        );
        let frame = screen.frame();
        assert!(in_queue(frame, "Request 6").is_some(), "{rows}");
        assert!(place(frame, "Usage").is_some());
    }
}

// [queue.show-all] [screen.rows]
#[test]
fn a_long_request_reaches_usage_and_keeps_the_reader_for_overflow() {
    let mut home = sample::busy();
    let report = (1..=100).map(|n| format!("Step {n}\n")).collect::<String>();
    home.needs = vec![Need {
        text: report,
        ..keys()
    }];
    let mut screen = at_the_queue((150, 76), FromDaemon::Event(HomeEvent::All(Box::new(home))));
    for rows in [76, 48, 62] {
        screen.resize(150, rows);
        let frame = screen.frame();
        let (_, last) = in_queue(frame, "Allow once").unwrap();
        let (_, usage) = place(frame, "Usage").unwrap();
        assert!(
            usage > last && usage - last <= 3,
            "{rows}: {last} to {usage}"
        );
        assert!(in_queue(frame, "Step 10").is_some());
        assert!(in_queue(frame, "Step 100").is_none());
        assert!(in_queue(frame, "Next").is_some());
    }
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
    assert!(in_queue(screen.frame(), "Allow once").is_some());
    assert_eq!(answered(&mut screen, pressed(Code::PageDown), 3_500), NONE);
    assert!(place(screen.frame(), "Step 1").is_none());
}

// [queue.show-all] [screen.widths]
#[test]
fn the_whole_mission_result_fits_in_the_preview_or_reader() {
    use crate::layout::Region;

    let checks: String = (1..=6)
        .map(|n| format!("[Region {n} DNS propagation](https://example.org/checks/dns/{n}/report) verified.\n"))
        .collect();
    let finished = finished_mission(&format!("{checks}Monitoring stopped."));
    for cols in [40, 60, 80, 122, 218, 219] {
        let mut screen = at_the_queue((cols, 27), feed([finished.clone()]));
        let region = if cols >= 219 {
            Region::Side
        } else {
            assert!(in_queue(screen.frame(), "Archive").is_some(), "{cols}");
            if in_queue(screen.frame(), "Next").is_some() {
                assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
            }
            Region::Main
        };
        let frame = screen.frame();
        let rows = frame.rows.iter().filter(|row| row.region == region);
        let text: String = rows
            .flat_map(|row| &row.spots)
            .map(|s| says(&s.what))
            .collect();
        // Every word and destination survives, even across a line break.
        let expected: String = (1..=6)
            .map(|n| format!("Region{n}DNSpropagationverified."))
            .collect();
        assert!(
            text.replace(' ', "")
                .contains(&(expected + "Monitoringstopped.")),
            "{cols}: {text}"
        );
        assert!(!text.contains("https://"), "{cols}: {text}");
        for n in 1..=6 {
            let url = format!("https://example.org/checks/dns/{n}/report");
            assert!(
                frame
                    .rows
                    .iter()
                    .filter(|row| row.region == region)
                    .flat_map(|row| &row.spots)
                    .filter_map(|s| s.tap.as_ref().and_then(markdown::WebLink::from_tap))
                    .any(|link| link.as_str() == url),
                "{cols}: {url}"
            );
        }
        for choice in ["Archive", "Keep paused"] {
            assert!(place(frame, choice).is_some(), "{cols}: {text}");
        }
    }
}

// [missions.stop] [queue.person-answers] Reading or resizing a result cannot select Archive.
#[test]
fn mission_lifecycle_notices_render_and_answer_at_narrow_and_wide_sizes() {
    let finished = finished_mission("DNS propagation verified.");
    let failed = Need {
        kind: NeedKind::MissionResult,
        client: None,
        session: None,
        mission: Some("m-fail".into()),
        failed: true,
        ..need(
            "n-fail",
            "Check release",
            "Mission failed\nEnded as failed after no answer before the deadline.",
            mission_choices(),
        )
    };
    let mut home = home([finished, failed]);
    home.missions = sample::busy().missions;
    home.missions[0].id = "m-done".into();
    home.missions[1].id = "m-fail".into();
    for width in [PHONE, WIDE] {
        let mut queue = Queue::default();
        let view = Cx {
            room: (width == WIDE).then_some(24),
            ..cx(width)
        };
        queue.enter(From::Above, &home, &view);
        let rendered = drawn(queue.lines(&home, &view));
        assert!(rendered.contains("○ Verify DNS"), "{width}: {rendered}");
        assert!(rendered.contains("Mission finished"), "{width}: {rendered}");
        assert!(rendered.contains("Archive"), "{width}: {rendered}");
        assert!(!rendered.contains("[Archive]"), "{width}: {rendered}");
        assert!(rendered.contains("Keep paused"), "{width}: {rendered}");
        assert!(rendered.contains("Open mission"), "{width}: {rendered}");
        if width == WIDE {
            assert!(rendered.contains("✗ Check release"), "{width}: {rendered}");
        } else {
            // Select the first option before moving down to Open mission.
            press_in(&mut queue, &home, &[Code::Right], &view);
            assert_eq!(press_in(&mut queue, &home, &[Code::Down], &view), Did::Done);
            let selected = drawn(queue.lines(&home, &view));
            assert_eq!(queue.on, Some(Choice::Open), "{width}: {selected}");
            assert!(selected.contains("[Open mission]"), "{width}: {selected}");
        }
        press_in(&mut queue, &home, &[Code::Down], &view);
        let second = drawn(queue.lines(&home, &view));
        assert!(second.contains("✗ Check release"), "{width}: {second}");
        assert!(second.contains("Mission failed"), "{width}: {second}");
    }
    let mut queue = entered(&home);
    assert!(!matches!(
        press(&mut queue, &home, &[Code::Enter]),
        Did::And(Then::Ask(_))
    ));
    let sent = press_in(&mut queue, &home, &[Code::Right, Code::Enter], &cx(WIDE));
    assert_eq!(
        sent,
        Did::And(Then::Ask(HomeRequest::Answer {
            need: "n-done".into(),
            seen: "1".into(),
            given: Given::One("0".into()),
        }))
    );
}

// [missions.stop] The collapsed row gives the outcome. The foot explains each choice.
#[test]
fn a_result_names_the_outcome_and_where_to_read_the_findings() {
    let home = sample::mission_result();
    let mut mixed = home.clone();
    mixed.needs.insert(0, store());
    let rows = draw(&entered(&mixed), &mixed, WIDE);
    assert!(rows.contains("Kept the retry limit."), "{rows}");
    assert!(!rows.contains("The manager marked"), "{rows}");
    let mut queue = entered(&home);
    for (effect, action) in [
        ("Close the mission’s tabs", "↵ archive"),
        ("Dismiss this notice", "↵ keep"),
        ("Show findings", "↵ open"),
    ] {
        press(&mut queue, &home, &[Code::Right]);
        let words = foot(&queue, &home, WIDE);
        assert!(words.contains(effect) && words.contains(action), "{words}");
    }
}

// [queue.changed] [missions.stop] Neither a key nor an earlier tap can archive a replacement.
#[test]
fn a_revised_report_needs_its_own_archive_choice() {
    let mut home = sample::mission_result();
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Right]);
    let old = queue.lines(&home, &cx(WIDE));
    assert!(drawn(old.clone()).contains("[Archive]"));
    home.needs[0].seen = "2".into();
    home.needs[0].text.push_str(" New evidence.");
    queue.changed(&home, &cx(WIDE));
    assert!(!draw(&queue, &home, WIDE).contains("[Archive]"));
    let tap = tap_in(&mut queue, &home, &old, "Archive", &cx(WIDE));
    assert!(!matches!(tap, Did::And(Then::Ask(_))));
    let enter = press(&mut queue, &home, &[Code::Enter]);
    assert!(!matches!(enter, Did::And(Then::Ask(_))));
}

// [missions.stop] [queue.first] [screen.widths] [screen.tap]
#[test]
fn a_result_alone_explains_the_choice_without_asking_for_an_answer() {
    let words = |frame: &Frame, which| {
        frame
            .rows
            .iter()
            .filter(|row| row.which == which)
            .flat_map(|row| &row.spots)
            .map(|s| says(&s.what))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let home = sample::mission_result();
    let result = home.needs[0].clone();
    let start = |cols| {
        let all = FromDaemon::Event(HomeEvent::All(Box::new(home.clone())));
        at_the_queue((cols, 36), all)
    };
    for cols in [40, 60, 80, 122, 219] {
        let mut screen = start(cols);
        let frame = screen.frame();
        let text = words(frame, Which::Queue);
        assert!(
            text.to_lowercase().contains("mission results"),
            "{cols}: {text}"
        );
        assert!(text.contains("No reply needed"), "{cols}: {text}");
        assert!(text.contains("Kept the retry limit."), "{cols}: {text}");
        assert!(place(frame, "Keep in Missions").is_some(), "{cols}: {text}");
        assert!(place(frame, "Later").is_none(), "{cols}: {text}");
        assert_eq!(lit(frame), None, "{cols}");
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        let text = words(screen.frame(), Which::Queue);
        assert!(text.contains("Archive closes"), "{cols}: {text}");
        assert!(text.contains("Neither starts work."), "{cols}: {text}");
        assert!(
            text.replace(' ', "").contains("/work/reports/uploads.md"),
            "{cols}: {text}"
        );
        screen.resize(80, 30);
        screen.frame();
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_000), NONE);
        let (col, row) = place(screen.frame(), "Keep in Missions").unwrap();
        screen.input(Input::Tap { col, row }, 5_000);
        assert!(asked(&mut screen).contains(&HomeRequest::Answer {
            need: result.id.clone(),
            seen: result.seen.clone(),
            given: Given::One("1".into())
        }));
        let mut screen = start(cols);
        let (col, row) = place(screen.frame(), "Open mission").unwrap();
        screen.input(Input::Tap { col, row }, 3_000);
        let frame = screen.frame();
        assert_eq!(frame.rows[frame.target().unwrap()].key, home.missions[0].id);
        let text = words(frame, Which::Missions);
        assert!(text.contains("Duplicate uploads"), "{cols}: {text}");
        assert!(text.contains("Missing retry receipts"), "{cols}: {text}");
        assert!(!asked(&mut screen).iter().any(|request| matches!(
            request,
            HomeRequest::Open { .. } | HomeRequest::Answer { .. }
        )));
    }
    let mut mixed = at_the_queue((80, 30), feed([store(), result]));
    let text = words(mixed.frame(), Which::Queue);
    assert!(text.to_lowercase().contains("needs you"), "{text}");
}

// [missions.stop] [queue.first] [screen.tap] A covered queue counts requests separately.
#[test]
fn a_covered_result_does_not_count_as_a_request_for_an_answer() {
    let mut home = sample::busy();
    let result = sample::mission_result().needs.remove(0);
    let other = Need {
        id: "second".into(),
        ..result.clone()
    };
    home.needs = vec![result];
    let mut screen = Screen::new(screen::parts(), None, None);
    screen.clock(sample::NOW, 0);
    screen.resize(54, 8);
    let feed = |home: &Home| FromDaemon::Event(HomeEvent::All(Box::new(home.clone())));
    screen.daemon(feed(&home), 0);
    screen.frame();
    screen.input(pressed(Code::Tab), 1_000);
    assert!(place(screen.frame(), "1 result").is_some());
    home.needs.push(other);
    home.version += 1;
    screen.daemon(feed(&home), 2_000);
    assert!(place(screen.frame(), "2 results").is_some());
    home.needs.insert(0, store());
    home.version += 1;
    screen.daemon(feed(&home), 3_000);
    let (col, row) = place(screen.frame(), "1 needs you").unwrap();
    screen.input(Input::Tap { col, row }, 4_000);
    let frame = screen.frame();
    assert_eq!(frame.rows[frame.target().unwrap()].key, key(&home.needs[0]));
    assert!(
        !asked(&mut screen)
            .iter()
            .any(|r| matches!(r, HomeRequest::Answer { .. }))
    );
}

// [queue.show-all] [screen.tap]
#[test]
fn down_from_the_choices_above_a_page_returns_to_its_text() {
    for lines in [8, 80] {
        let request = Need {
            text: (0..lines).map(|i| format!("step-{i}\n")).collect(),
            reply: Reply::Several {
                answers: answers(&[("0", "Docs"), ("1", "Tests")]),
            },
            ..store()
        };
        let home = home([request]);
        let mut queue = entered(&home);
        press(&mut queue, &home, &[Code::Enter]);
        if lines == 8 {
            // The whole request fits. The choices already have the highlight.
            assert!(here(&queue, &home, &cx(WIDE)).contains("[· Docs]"));
        } else {
            assert_eq!(tap(&mut queue, &home, "· Tests"), Did::Done);
        }
        press(&mut queue, &home, &[Code::Down]);
        assert!(here(&queue, &home, &cx(WIDE)).contains("step-0"));
        if lines == 80 {
            press(&mut queue, &home, &[Code::Down]);
            let page = here(&queue, &home, &cx(WIDE));
            assert_eq!(tap(&mut queue, &home, "· Docs"), Did::Done);
            press(&mut queue, &home, &[Code::Down]);
            assert_eq!(here(&queue, &home, &cx(WIDE)), page);
            assert_eq!(queue.ticks(&home.needs[0]), &[0, 1]);
        }
    }
}

// [queue.show-all] [queue.unsure] [screen.guard]
#[test]
fn reaching_the_choices_does_not_preselect_a_sensitive_answer() {
    for (care, unchecked) in [(true, false), (false, true)] {
        let request = Need {
            care,
            unchecked,
            text: "Read this line.\n".repeat(80),
            ..keys()
        };
        let home = home([request]);
        let mut queue = entered(&home);
        press(&mut queue, &home, &[Code::Enter]);
        for key in [
            Key {
                ctrl: true,
                ..Key::plain(Code::Up)
            },
            Key {
                alt: true,
                ..Key::plain(Code::Up)
            },
            Key {
                shift: true,
                ..Key::plain(Code::Up)
            },
        ] {
            assert_eq!(queue.key(key, &home, &cx(WIDE)), Did::Pass);
            assert!(here(&queue, &home, &cx(WIDE)).contains("Read this line."));
        }
        press(&mut queue, &home, &[Code::Up; 3]);
        assert!(here(&queue, &home, &cx(WIDE)).contains("Allow once"));
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), say(CHOOSE));
        assert_eq!(
            press(&mut queue, &home, &[Code::Right, Code::Enter]),
            answer("keys", Given::One("allow_once".into()))
        );
    }
}

// [queue.show-all] [screen.widths] [queue.person-answers]
#[test]
fn wrapped_choices_without_a_default_let_down_return_to_the_text() {
    for (care, unchecked) in [(true, false), (false, true)] {
        let home = home([Need {
            care,
            unchecked,
            text: "Check this edit.\n".repeat(59),
            ..keys()
        }]);
        let mut queue = entered(&home);
        let pane = cx(30);
        press_in(&mut queue, &home, &[Code::Enter], &pane);
        let start = here(&queue, &home, &pane);
        assert!(start.contains("Check this edit."), "{start}");
        press_in(&mut queue, &home, &[Code::Up], &pane);
        let row = here(&queue, &home, &pane);
        assert!(row.contains("Open") && !row.contains("Allow once"), "{row}");
        assert!(foot(&queue, &home, pane.width).ends_with("←→ choose"));
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &pane),
            say(CHOOSE)
        );
        press_in(&mut queue, &home, &[Code::Down], &pane);
        assert_eq!(here(&queue, &home, &pane), start);
        assert_eq!(queue.on, None);
        press_in(&mut queue, &home, &[Code::Up, Code::Right], &pane);
        assert!(here(&queue, &home, &pane).contains("[Allow once]"));
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &pane),
            answer("keys", Given::One("allow_once".into()))
        );
    }
}

// [queue.show-all] [queue.changed] [screen.widths]
#[test]
fn returning_from_the_choices_keeps_the_end_and_the_answer() {
    let home = home([Need {
        text: "Read this line.\n".repeat(80),
        ..keys()
    }]);
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Enter]);
    // Screens saved before the choices could be reached from the top.
    let saved = queue.save();
    assert_eq!(
        saved["place"]["page"],
        serde_json::json!([0, WIDE - INDENT])
    );
    queue.restore(saved);
    press(&mut queue, &home, &[Code::Up, Code::Right]);
    let mut restored = Queue::default();
    restored.restore(queue.save());
    restored.changed(&home, &cx(WIDE));
    assert!(here(&restored, &home, &cx(WIDE)).contains("[Reject]"));
    press(&mut restored, &home, &[Code::Down]);
    assert!(here(&restored, &home, &cx(WIDE)).contains("Read this line."));
    press(&mut restored, &home, &[Code::Up]);
    assert!(here(&restored, &home, &cx(WIDE)).contains("[Reject]"));
    assert!(here(&restored, &home, &cx(PHONE)).contains("Read this line."));
    press_in(&mut restored, &home, &[Code::Up], &cx(PHONE));
    assert!(here(&restored, &home, &cx(PHONE)).contains("[Reject]"));
}

// [queue.show-all] [queue.person-answers]
#[test]
fn moving_between_an_expanded_question_and_its_field_keeps_the_draft() {
    let home = home([Need {
        text: "Read this line.\n".repeat(80),
        ..name()
    }]);
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Enter, Code::Up]);
    assert_eq!(queue.paste("My draft", &home, &cx(WIDE)), Did::Done);
    press(&mut queue, &home, &[Code::Down]);
    assert!(here(&queue, &home, &cx(WIDE)).contains("Read this line."));
    press(&mut queue, &home, &[Code::Up]);
    assert_eq!(queue.field().unwrap().text(), "My draft");
    assert_eq!(
        press(&mut queue, &home, &[Code::Enter]),
        ask(said(&home.needs[0], "My draft"))
    );
}

// [queue.show-all] [screen.widths] [screen.guard]
#[test]
fn up_from_the_first_page_reaches_the_choices_above_it() {
    for size in [(27, 14), (40, 20), (60, 22), (80, 24), (120, 32), (240, 48)] {
        let long = Need {
            text: (0..100).map(|i| format!("step-{i}\n")).collect(),
            ..keys()
        };
        let mut screen = at_the_queue(size, feed([long]));
        let press = |screen: &mut Screen, code, ms| {
            assert_eq!(
                answered(screen, pressed(code), ms),
                NONE,
                "{size:?} {code:?}"
            );
        };
        press(&mut screen, Code::Enter, 3_000);
        let first = |screen: &mut Screen| in_queue(screen.frame(), "step-0");
        let start = first(&mut screen).unwrap();
        assert_eq!(lit(screen.frame()), None);
        press(&mut screen, Code::Up, 3_500);
        let on = lit(screen.frame()).expect("Up reaches the choices");
        let (_, choice) = in_queue(screen.frame(), &on).unwrap();
        assert_eq!(choice + 1, start.1, "{size:?}");
        press(&mut screen, Code::Down, 4_000);
        assert_eq!(lit(screen.frame()), None, "{size:?}");
        assert_eq!(first(&mut screen), Some(start));
        press(&mut screen, Code::Down, 4_500);
        assert_eq!(first(&mut screen), None, "{size:?}");
        press(&mut screen, Code::Up, 5_000);
        assert_eq!(first(&mut screen), Some(start));
        assert_eq!(lit(screen.frame()), None);
        press(&mut screen, Code::Up, 5_500);
        assert_eq!(lit(screen.frame()), Some(on));
        // Return to the first answer, even when the actions wrap.
        for n in 0..3 {
            press(&mut screen, Code::Left, 6_000 + n * 500);
        }
        assert_eq!(lit(screen.frame()).as_deref(), Some("Allow once"));
        assert!(in_queue(screen.frame(), "step-0").is_some(), "{size:?}");
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 8_000), ["keys"]);
    }
}

// [queue.show-all] [screen.widths] [screen.guard]
#[test]
fn down_on_the_last_visible_page_reaches_the_choices_in_one_press() {
    for size in [(40, 20), (60, 22), (80, 24), (120, 32)] {
        let long = Need {
            text: (0..49).map(|i| format!("step-{i}\n")).collect(),
            ..keys()
        };
        let mut screen = at_the_queue(size, feed([long]));
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        for n in 1..=49 {
            if in_queue(screen.frame(), "step-48").is_some() {
                break;
            }
            assert_eq!(
                answered(&mut screen, pressed(Code::PageDown), 3_000 + n * 500),
                NONE
            );
        }
        assert!(in_queue(screen.frame(), "step-48").is_some(), "{size:?}");
        assert_eq!(lit(screen.frame()), None, "{size:?}");
        assert_eq!(answered(&mut screen, pressed(Code::Down), 28_000), NONE);
        assert_eq!(
            lit(screen.frame()).as_deref(),
            Some("Allow once"),
            "{size:?}"
        );
    }
}

// [queue.show-all] [screen.tap] [screen.guard]
#[test]
fn up_from_the_first_page_after_scrolling_reaches_the_same_choices() {
    for size in [(27, 14), (40, 20), (60, 22), (80, 24)] {
        let long = Need {
            text: (0..100).map(|i| format!("step-{i}\n")).collect(),
            ..keys()
        };
        for (wheel, pages) in [(false, 1), (true, 1), (false, 2), (true, 2)] {
            let mut screen = at_the_queue(size, feed([long.clone()]));
            assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
            assert_eq!(answered(&mut screen, pressed(Code::Down), 3_500), NONE);
            if pages == 2 {
                assert_eq!(answered(&mut screen, pressed(Code::Down), 4_000), NONE);
            }
            let (col, row) = place(screen.frame(), "Top").unwrap();
            let top = if wheel {
                Input::Wheel { by: -100, col, row }
            } else {
                Input::Tap { col, row }
            };
            assert_eq!(answered(&mut screen, top, 4_500), NONE);
            let (_, start) = in_queue(screen.frame(), "step-0").unwrap();
            // Adjacent pages can overlap. The old mark may still be visible.
            if size == (80, 24) {
                assert_eq!(screen.frame().target().is_some(), pages == 1);
            }
            assert_eq!(answered(&mut screen, pressed(Code::Up), 5_000), NONE);
            let label = lit(screen.frame()).unwrap();
            assert_eq!(in_queue(screen.frame(), &label).unwrap().1 + 1, start);
        }
    }
}

// [queue.show-all] [screen.tap]
#[test]
fn down_after_scrolling_and_ticking_a_choice_returns_to_the_visible_page() {
    let request = Need {
        text: (0..100).map(|i| format!("step-{i}\n")).collect(),
        reply: Reply::Several {
            answers: answers(&[("0", "Docs"), ("1", "Tests")]),
        },
        ..store()
    };
    for button in ["Next", "End"] {
        let mut screen = at_the_queue((80, 24), feed([request.clone()]));
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        for (ms, label) in [(3_500, button), (4_000, "· Tests")] {
            let (col, row) = place(screen.frame(), label).unwrap();
            assert_eq!(answered(&mut screen, Input::Tap { col, row }, ms), NONE);
        }
        assert_eq!(lit(screen.frame()).as_deref(), Some("✓ Tests"));
        let first = (1..100)
            .find(|i| place(screen.frame(), &format!("step-{i}")).is_some())
            .unwrap();
        assert_eq!(answered(&mut screen, pressed(Code::Down), 4_500), NONE);
        let frame = screen.frame();
        let at = frame.rows[frame.target().unwrap()].y;
        assert_eq!(
            place(frame, &format!("step-{first}")).map(|(_, y)| y),
            Some(at),
            "{button}"
        );
        let (col, row) = in_queue(frame, "Send").unwrap();
        screen.input(Input::Tap { col, row }, 5_000);
        assert_eq!(
            asked(&mut screen),
            [HomeRequest::Answer {
                need: request.id.clone(),
                seen: request.seen.clone(),
                given: Given::Several(vec!["1".into()]),
            }]
        );
    }
}

// [queue.show-all] [screen.widths]
#[test]
fn up_after_scrolling_to_a_full_screen_of_choices_stays_with_them() {
    let request = Need {
        text: "Read this line.\n".repeat(60),
        reply: Reply::One {
            answers: (0..20)
                .map(|n| Answer {
                    id: n.to_string(),
                    label: format!("Choose folder number {n}"),
                    opens: false,
                    covers: None,
                })
                .collect(),
        },
        ..store()
    };
    let mut screen = at_the_queue((40, 16), feed([request]));
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
    assert_eq!(answered(&mut screen, pressed(Code::Down), 3_500), NONE);
    let (col, row) = place(screen.frame(), "Top").unwrap();
    assert_eq!(answered(&mut screen, Input::Tap { col, row }, 4_000), NONE);
    assert!(place(screen.frame(), "Choose folder number 0").is_some());
    assert!(place(screen.frame(), "Read this line.").is_none());
    assert_eq!(answered(&mut screen, pressed(Code::Up), 4_500), NONE);
    assert!(lit(screen.frame()).is_some());
}

// [queue.show-all] [screen.tap] [screen.guard]
#[test]
fn long_requests_keep_the_answers_above_the_text_and_page_by_tap() {
    for size in [(27, 14), (40, 20), (60, 22), (80, 24), (120, 32)] {
        let long = Need {
            text: (0..84).map(|i| format!("./step-{i}\n")).collect(),
            ..keys()
        };
        let mut screen = at_the_queue(size, feed([long]));
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        let mut ms = 3_000;
        let mut hit = |screen: &mut Screen, words| {
            let (col, row) = place(screen.frame(), words).unwrap_or_else(|| {
                panic!(
                    "{size:?} missing {words} in {:?}",
                    on_screen(screen.frame())
                )
            });
            ms += 500;
            answered(screen, Input::Tap { col, row }, ms)
        };
        let allow = place(screen.frame(), "Allow once").expect("pinned answer");
        assert!(allow.1 < place(screen.frame(), "./step-0").unwrap().1);
        for _ in 0..84 {
            if place(screen.frame(), "./step-83").is_some() {
                break;
            }
            assert_eq!(hit(&mut screen, "Next"), NONE);
            assert_eq!(place(screen.frame(), "Allow once"), Some(allow), "{size:?}");
        }
        assert!(place(screen.frame(), "./step-83").is_some(), "{size:?}");
        assert_eq!(hit(&mut screen, "Allow once"), ["keys"], "{size:?}");
    }
}

// [queue.show-all] [queue.changed] [screen.guard]
#[test]
fn jumping_to_the_end_and_resizing_cannot_answer_a_replacement() {
    let request = Need {
        text: (0..80).map(|i| format!("step-{i}\n")).collect(),
        ..keys()
    };
    let mut screen = at_the_queue((40, 20), feed([request.clone()]));
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
    let tap = |screen: &mut Screen, words| {
        let (col, row) = place(screen.frame(), words).unwrap();
        Input::Tap { col, row }
    };
    let end = tap(&mut screen, "End");
    assert_eq!(answered(&mut screen, end, 3_500), NONE);
    assert!(place(screen.frame(), "step-79").is_some());
    screen.resize(27, 14);
    screen.frame();
    let next = tap(&mut screen, "Next");
    assert_eq!(answered(&mut screen, next, 4_500), NONE);
    let allow = tap(&mut screen, "Allow once");
    let replacement = Need {
        seen: "2".into(),
        text: "Something else".into(),
        ..request
    };
    screen.daemon(feed([replacement]), 5_000);
    assert_eq!(answered(&mut screen, allow, 5_000), NONE);
}

// [queue.show-all] [screen.tap] [screen.widths]
#[test]
fn writing_above_a_long_question_does_not_hide_later_or_open() {
    for size in [(27, 14), (40, 20), (80, 24)] {
        let long = Need {
            text: "A line of context\n".repeat(80),
            ..name()
        };
        let mut screen = at_the_queue(size, feed([long]));
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        let text = place(screen.frame(), "A line of context").unwrap();
        for label in [HINT, "Later", "Open"] {
            let (_, row) =
                place(screen.frame(), label).unwrap_or_else(|| panic!("{size:?} {label}"));
            assert!(row < text.1, "{label} {size:?}");
        }
        let (col, row) = place(screen.frame(), HINT).unwrap();
        assert_eq!(answered(&mut screen, Input::Tap { col, row }, 3_500), NONE);
        assert_eq!(
            answered(&mut screen, Input::Paste("Plans".into()), 4_000),
            NONE
        );
        assert!(place(screen.frame(), "Plans").is_some());
        screen.input(pressed(Code::Enter), 4_500);
        assert_eq!(asked(&mut screen), [said(&name(), "Plans")]);
    }
}

// [queue.show-all] [screen.tap] [screen.guard]
#[test]
fn the_arrows_continue_where_a_tap_or_wheel_left_a_long_request() {
    for size in [(27, 14), (40, 20), (80, 24)] {
        let long = Need {
            text: (0..100)
                .map(|i| format!("step-{i}"))
                .collect::<Vec<_>>()
                .join("\n"),
            ..keys()
        };
        let mut screen = at_the_queue(size, feed([long]));
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
        let (col, row) = place(screen.frame(), "End").unwrap();
        assert_eq!(answered(&mut screen, Input::Tap { col, row }, 3_500), NONE);
        for ms in [4_000, 4_500] {
            assert!(place(screen.frame(), "step-99").is_some());
            assert_eq!(answered(&mut screen, pressed(Code::Down), ms), NONE);
            assert!(place(screen.frame(), "step-99").is_some(), "{size:?}");
            if ms == 4_000 {
                // Return to reading, then scroll independently of the keyboard.
                assert_eq!(answered(&mut screen, pressed(Code::Up), 4_100), NONE);
                assert_eq!(
                    answered(
                        &mut screen,
                        Input::Wheel {
                            col: 4,
                            by: 100,
                            row: 0
                        },
                        4_200
                    ),
                    NONE
                );
            }
        }
        assert_eq!(lit(screen.frame()).as_deref(), Some("Allow once"));
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 5_000), ["keys"]);
    }
}

// [queue.show-all] [screen.tap]
#[test]
fn switching_between_page_buttons_and_keys_never_skips_a_partial_page() {
    for size in [(27, 14), (40, 20), (80, 24)] {
        let steps: Vec<_> = (0..120).map(|i| format!("step-{i}")).collect();
        let long = Need {
            text: steps.join("\n"),
            ..keys()
        };
        for (button, direction) in [("Next", Code::Down), ("Prev", Code::Up)] {
            let mut screen = at_the_queue(size, feed([long.clone()]));
            assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), NONE);
            for (ms, label) in [
                (3_500, if button == "Next" { "Top" } else { "End" }),
                (4_000, button),
                (4_500, button),
            ] {
                let (col, row) = place(screen.frame(), label).unwrap();
                assert_eq!(answered(&mut screen, Input::Tap { col, row }, ms), NONE);
            }
            let mut shown =
                (0..steps.len()).filter(|i| place(screen.frame(), &steps[*i]).is_some());
            let next = if direction == Code::Down {
                shown.next_back().unwrap() + 1
            } else {
                shown.next().unwrap() - 1
            };
            assert_eq!(answered(&mut screen, pressed(direction), 5_000), NONE);
            assert!(
                place(screen.frame(), &steps[next]).is_some(),
                "{size:?} {direction:?} skipped {next}"
            );
        }
    }
}

// [queue.changed] [queue.person-answers]
#[test]
fn a_terminal_draft_never_becomes_a_saved_or_reusable_answer() {
    for width in [30, 40, 60, 80, 120] {
        let mut q = name();
        q.seen = "question-example-1".into();
        let mut screen = home([q]);
        let mut queue = entered(&screen);
        let context = cx(width);
        press_in(
            &mut queue,
            &screen,
            &"Canary".chars().map(Code::Char).collect::<Vec<_>>(),
            &context,
        );
        assert!(draw(&queue, &screen, width).contains("Canary"));
        assert!(!queue.save().to_string().contains("Canary"));
        screen.needs[0].seen = "question-example-2".into();
        screen.needs[0].text = "Which file?".into();
        queue.changed(&screen, &context);
        assert!(!draw(&queue, &screen, width).contains("Canary"));
        assert!(!queue.save().to_string().contains("Canary"));
    }
}

fn client_question() -> Need {
    Need {
        seen: "question-1".into(),
        text: "Which file?".into(),
        ..name()
    }
}

fn answer_draft(text: &str) -> HomeReply {
    HomeReply::AnswerDraft {
        text: vapor_proto::home::AnswerDraft(text.into()),
        room: (6, 70),
    }
}

fn tap_edit_draft(screen: &mut Screen, ms: u64) -> u64 {
    let (col, row) = place(screen.frame(), "Edit draft…").unwrap();
    screen.input(Input::Tap { col, row }, ms);
    screen
        .effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(n, HomeRequest::ReadAnswer { .. }) => Some(n),
            _ => None,
        })
        .unwrap()
}

fn unfinished() -> Need {
    Need {
        reply: Reply::One {
            answers: answers(&[
                ("pick-1", "Small"),
                ("pick-2", "Large"),
                ("edit-draft", "Edit draft…"),
            ]),
        },
        ..client_question()
    }
}

// [queue.first] [queue.person-answers] The first Enter opens the terminal
// draft. Only Enter in the field or Send can submit the visible words.
#[test]
fn edit_draft_opens_the_current_answer_with_a_key_or_tap() {
    let q = unfinished();
    let home = home([q.clone()]);
    let request = HomeRequest::ReadAnswer {
        need: q.id.clone(),
        seen: q.seen.clone(),
    };
    for width in [30, 40, 60, 72, 80, 120] {
        let cx = cx(width);
        for mouse in [false, true] {
            let mut queue = entered(&home);
            let before = draw(&queue, &home, width);
            assert!(
                before.contains("Small")
                    && before.contains("Large")
                    && before.contains("[Edit draft…]"),
                "{before}"
            );
            let start = if mouse {
                let lines = queue.lines(&home, &cx);
                tap_in(&mut queue, &home, &lines, "Edit draft…", &cx)
            } else {
                press_in(&mut queue, &home, &[Code::Enter], &cx)
            };
            assert_eq!(start, ask(request.clone()));
            assert_eq!(press_in(&mut queue, &home, &[Code::Enter], &cx), Did::Done);
            assert!(!queue.writing && queue.sent.is_empty());
            let answer = answer_draft("North");
            queue.reply_to(&request, answer.clone(), &home, &cx);
            assert!(queue.writing && draw(&queue, &home, width).contains("North"));
            press_in(&mut queue, &home, &[Code::Char('2'), Code::Esc], &cx);
            assert!(!queue.writing && queue.sent.is_empty());
            queue.reply_to(&request, answer, &home, &cx);
            queue.changed(&home, &cx);
            assert!(!queue.save().to_string().contains("North"));
            assert_eq!(press_in(&mut queue, &home, &[Code::Enter], &cx), Did::Done);
            assert!(queue.writing && draw(&queue, &home, width).contains("North2"));
            let send = if mouse {
                let rows = queue.lines(&home, &cx);
                assert_eq!(
                    tap_in(&mut queue, &home, &rows, "Edit draft…", &cx),
                    Did::Done
                );
                assert!(queue.sent.is_empty());
                tap_in(&mut queue, &home, &rows, "Send", &cx)
            } else {
                press_in(&mut queue, &home, &[Code::Enter], &cx)
            };
            assert_eq!(send, ask(said(&q, "North2")));
        }
    }
}

// [queue.first] Even a long menu can open its draft without sending.
#[test]
fn reading_a_long_question_can_start_at_the_draft() {
    let q = Need {
        text: wrapped_question().text,
        ..unfinished()
    };
    let home = home([q.clone()]);
    for width in [40, 60, 72, 80, 120] {
        let mut queue = entered(&home);
        let cx = cx(width);
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &cx),
            ask(HomeRequest::ReadAnswer {
                need: q.id.clone(),
                seen: q.seen.clone()
            }),
            "{width}"
        );
        assert!(queue.sent.is_empty());
    }
}

// [screen.tap] [queue.first] A tap usually holds the row under the
// finger. The last line of a long draft needs the cursor in view.
#[test]
fn tapping_edit_draft_shows_the_last_line_on_a_short_phone_screen() {
    let mut question = wrapped_question();
    question.from = "Pick a size for the next image".into();
    question.reply = Reply::One {
        answers: answers(&[
            ("pick-1", "Use the original size"),
            ("pick-2", "Fit to the window"),
            ("edit-draft", "Edit draft…"),
        ]),
    };
    let mut screen = at_the_queue((40, 24), feed([question]));
    let number = tap_edit_draft(&mut screen, 3_000);
    let text = "Use the size of the first image and keep the margins flexible for a narrow window and a larger display";
    let reply = answer_draft(text);
    screen.daemon(FromDaemon::Reply(number, reply), 3_100);
    let visible = |screen: &mut Screen, end| {
        let frame = screen.frame();
        assert!(
            frame
                .rows
                .iter()
                .any(|row| row.which == Which::Queue && row.cursor.is_some())
        );
        assert!(in_queue(frame, end).is_some());
    };
    visible(&mut screen, "display");
    assert_eq!(
        answered(&mut screen, Input::Paste(" too".into()), 4_000),
        NONE
    );
    assert_eq!(answered(&mut screen, pressed(Code::Esc), 5_000), NONE);
    let (col, row) = place(screen.frame(), "Edit draft…").unwrap();
    screen.input(Input::Tap { col, row }, 6_000);
    visible(&mut screen, "display too");
    assert!(asked(&mut screen).is_empty());
}

// [queue.show-all] [screen.widths] A page count must not include
// rows hidden above a draft that opened under the person's finger.
#[test]
fn a_short_pane_can_page_past_a_blank_line_above_the_draft() {
    let q = Need {
        // Codex separates its question from its first choice.
        text: (1..=10)
            .map(|n| {
                if n == 6 {
                    "\n".into()
                } else {
                    format!("Question line {n:02}\n")
                }
            })
            .collect(),
        from: "Pick a size for the next image".into(),
        reply: Reply::One {
            answers: answers(&[
                ("pick-1", "Use the original size"),
                ("pick-2", "Fit to the window"),
                ("edit-draft", "Edit draft…"),
            ]),
        },
        ..unfinished()
    };
    let mut screen = at_the_queue((40, 18), feed([q.clone()]));
    let number = tap_edit_draft(&mut screen, 3_000);
    let text = "Use the size of the first image and keep the margins flexible for a narrow window and a larger display";
    screen.daemon(FromDaemon::Reply(number, answer_draft(text)), 3_100);
    let tap = |screen: &mut Screen, label, ms| {
        let (col, row) = place(screen.frame(), label).unwrap();
        answered(screen, Input::Tap { col, row }, ms)
    };
    assert!(in_queue(screen.frame(), "Next").is_some());
    let mut saw_seven = false;
    for step in 0..10 {
        saw_seven |= in_queue(screen.frame(), "Question line 07").is_some();
        if in_queue(screen.frame(), "Question line 10").is_some() {
            break;
        }
        assert_eq!(tap(&mut screen, "Next", 5_000 + step * 500), NONE);
    }
    assert!(saw_seven);
    assert!(in_queue(screen.frame(), "Question line 10").is_some());
    assert_eq!(tap(&mut screen, "Send", 11_000), [q.id]);
}

// [queue.person-answers] Keys sent while the editor opens belong to
// this draft. Enter cannot submit text the person hasn't seen.
#[test]
fn typing_while_a_draft_opens_never_starts_a_session() {
    for cols in [40, 80, 120] {
        let mut screen = at_the_queue((cols, 32), feed([unfinished()]));
        let number = tap_edit_draft(&mut screen, 3_000);
        screen.input(pressed(Code::Char('x')), 3_100);
        screen.input(Input::Paste("yz".into()), 3_200);
        screen.input(pressed(Code::Enter), 3_300);
        screen.settle(4_000);
        assert!(!asked(&mut screen).iter().any(|r| matches!(
            r,
            HomeRequest::Start { .. } | HomeRequest::Answer { .. } | HomeRequest::ReadAnswer { .. }
        )));
        let reply = answer_draft("North");
        screen.daemon(FromDaemon::Reply(number, reply), 4_100);
        assert!(in_queue(screen.frame(), "Northxyz").is_some());
        assert!(
            !screen
                .frame()
                .rows
                .iter()
                .any(|row| row.which != Which::Queue
                    && row.spots.iter().any(
                        |spot| matches!(&spot.what, What::Words(s, _) if s.as_str().contains("xyz"))
                    ))
        );
    }
}

// [queue.first] Editing shortcuts during a slow draft read belong to
// the requested answer. Enter cannot send text the person hasn't seen.
#[test]
fn a_native_write_in_replays_edits_typed_while_opening() {
    for (code, expected) in [
        ('u', "South"),
        ('w', "Go South"),
        ('h', "Go NortSouth"),
        ('d', "Go NorthSouth"),
        ('k', "Go NorthSouth"),
    ] {
        let mut question = unfinished();
        question.seen = vapor_proto::below::terminal_version(1, 2, true);
        let mut screen = at_the_queue((40, 26), feed([question.clone()]));
        let number = tap_edit_draft(&mut screen, 3_000);
        screen.input(
            Input::Key(Key {
                ctrl: true,
                ..Key::plain(Code::Char(code))
            }),
            3_100,
        );
        screen.input(Input::Paste("South".into()), 3_200);
        screen.input(pressed(Code::Enter), 3_300);
        screen.settle(4_000);
        assert!(asked(&mut screen).is_empty());
        let reply = HomeReply::PaneDraft {
            text: vapor_proto::home::AnswerDraft("Go North".into()),
            picks: vec![],
        };
        screen.daemon(FromDaemon::Reply(number, reply), 4_100);
        assert!(in_queue(screen.frame(), expected).is_some(), "ctrl+{code}");
        screen.input(pressed(Code::Enter), 5_000);
        assert_eq!(asked(&mut screen), vec![said(&question, expected)]);
    }
}

// [queue.first] After editing starts, a cursor key cannot put
// another option under Enter while the client returns the draft.
#[test]
fn moving_in_pending_text_cannot_answer_a_neighboring_choice() {
    for cols in [40, 120] {
        for original in ["Go N", "North"] {
            let question = unfinished();
            let mut screen = at_the_queue((cols, 26), feed([question.clone()]));
            let number = tap_edit_draft(&mut screen, 3_000);
            if original == "Go N" {
                screen.input(Input::Paste("rth".into()), 3_050);
                for i in 0..3 {
                    screen.input(pressed(Code::Left), 3_100 + i);
                }
                screen.input(Input::Paste("o".into()), 3_200);
            } else {
                screen.input(pressed(Code::Home), 3_100);
                screen.input(Input::Paste("Go ".into()), 3_200);
            }
            screen.input(pressed(Code::Enter), 3_300);
            screen.settle(4_000);
            assert!(asked(&mut screen).is_empty());
            screen.daemon(FromDaemon::Reply(number, answer_draft(original)), 4_100);
            assert!(in_queue(screen.frame(), "Go North").is_some());
            screen.input(pressed(Code::Enter), 5_000);
            assert_eq!(asked(&mut screen), vec![said(&question, "Go North")]);
        }
    }
}

// [queue.changed] A resize holds back Enter while the highlighted
// action moves. Editing the loaded answer in that interval must never
// put those keystrokes into a new session.
#[test]
fn replacing_the_highlighted_draft_after_a_resize_stays_in_needs_you() {
    for (start, end) in [(72, 40), (60, 120), (120, 60)] {
        let question = unfinished();
        let mut screen = at_the_queue((start, 26), feed([question.clone()]));
        let number = tap_edit_draft(&mut screen, 3_000);
        screen.daemon(FromDaemon::Reply(number, answer_draft("North")), 3_100);
        screen.input(pressed(Code::Esc), 4_000);
        screen.resize(end, 26);
        screen.settle(4_050);
        assert!(in_queue(screen.frame(), "North").is_some());
        screen.input(pressed(Code::Enter), 4_060);
        screen.input(
            Input::Key(Key {
                ctrl: true,
                ..Key::plain(Code::Char('u'))
            }),
            4_075,
        );
        for (index, letter) in "South".chars().enumerate() {
            screen.input(pressed(Code::Char(letter)), 4_100 + index as u64);
        }
        assert!(
            in_queue(screen.frame(), "South").is_some(),
            "{start} to {end}"
        );
        assert!(in_queue(screen.frame(), "North").is_none());
        assert!(!asked(&mut screen).iter().any(|request| matches!(
            request,
            HomeRequest::Start { .. } | HomeRequest::Answer { .. } | HomeRequest::ReadAnswer { .. }
        )));
        screen.input(pressed(Code::Enter), 5_000);
        assert_eq!(asked(&mut screen), vec![said(&question, "South")]);
    }
}

// [queue.first] Continue typing at the break between words. Keep
// internal spaces when the client can show the entire answer on one row.
#[test]
fn keep_the_last_space_when_continuing_a_draft() {
    for cols in [40, 80, 120] {
        let question = unfinished();
        let mut screen = at_the_queue((cols, 32), feed([question.clone()]));
        let number = tap_edit_draft(&mut screen, 3_000);
        screen.daemon(FromDaemon::Reply(number, answer_draft("North  ")), 3_100);
        screen.input(Input::Paste("wind".into()), 3_200);
        assert!(in_queue(screen.frame(), "North  wind").is_some());
        screen.input(pressed(Code::Enter), 4_000);
        assert_eq!(asked(&mut screen), vec![said(&question, "North  wind")]);
    }
}

// [queue.changed] A bad edit must never move typing to the new-session
// prompt. Keep the cursor in the same answer until it can be sent.
#[test]
fn correct_an_unverifiable_edit_in_the_same_field() {
    for cols in [40, 80, 120] {
        let question = unfinished();
        let mut screen = at_the_queue((cols, 32), feed([question.clone()]));
        let number = tap_edit_draft(&mut screen, 3_000);
        let reply = HomeReply::AnswerDraft {
            text: vapor_proto::home::AnswerDraft("North".into()),
            room: (6, 10),
        };
        screen.daemon(FromDaemon::Reply(number, reply), 3_100);
        screen.input(Input::Paste("  wind".into()), 3_200);
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_000), NONE);
        assert!(in_queue(screen.frame(), "North  wind").is_some());
        assert!(
            screen
                .frame()
                .rows
                .iter()
                .flat_map(|row| &row.spots)
                .any(|spot| says(&spot.what).contains("single spaces"))
        );
        for i in 0..4 {
            screen.input(pressed(Code::Left), 5_000 + i * 10);
        }
        screen.input(pressed(Code::Backspace), 5_100);
        assert!(in_queue(screen.frame(), "North wind").is_some());
        screen.input(pressed(Code::Enter), 6_000);
        assert_eq!(asked(&mut screen), vec![said(&question, "North wind")]);
    }
}

// [queue.changed] A terminal answer must be one line and fit the
// client's byte limit. Keep the editor open to correct it. The broker
// and hook have a separate channel that can take multiple lines.
#[test]
fn a_native_write_in_keeps_an_unsendable_edit_in_the_same_field() {
    for cols in [40, 80, 120] {
        for extra in ["\nwind".to_owned(), "東".repeat(1_332)] {
            let mut q = unfinished();
            q.seen = vapor_proto::below::terminal_version(1, 2, true);
            let mut screen = at_the_queue((cols, 32), feed([q.clone()]));
            let number = tap_edit_draft(&mut screen, 3_000);
            let reply = HomeReply::PaneDraft {
                text: vapor_proto::home::AnswerDraft("North".into()),
                picks: vec![],
            };
            screen.daemon(FromDaemon::Reply(number, reply), 3_100);
            screen.input(Input::Paste(extra), 3_200);
            assert_eq!(answered(&mut screen, pressed(Code::Enter), 4_000), NONE);
            assert!(
                screen
                    .frame()
                    .rows
                    .iter()
                    .any(|r| r.which == Which::Queue && r.cursor.is_some())
            );
            screen.input(pressed(Code::All), 5_000);
            screen.input(Input::Paste("South".into()), 5_100);
            screen.input(pressed(Code::Enter), 6_000);
            assert_eq!(asked(&mut screen), vec![said(&q, "South")]);
        }
    }
}

// [queue.changed] A late response must not move the cursor back to a
// question or put a draft on another revision of the same queue item.
#[test]
fn a_late_draft_cannot_take_focus_or_replace_a_choice() {
    let q = unfinished();
    let first = home([q.clone()]);
    let request = HomeRequest::ReadAnswer {
        need: q.id.clone(),
        seen: q.seen.clone(),
    };
    let cx = cx(WIDE);
    for replaced in [true, false] {
        let mut queue = entered(&first);
        assert_eq!(
            press_in(&mut queue, &first, &[Code::Enter], &cx),
            ask(request.clone())
        );
        let mut next = q.clone();
        if replaced {
            next.seen = "question-2".into();
        } else {
            press_in(&mut queue, &first, &[Code::Left], &cx);
        }
        let next = home([next]);
        queue.changed(&next, &cx);
        let reply = answer_draft("North");
        queue.reply_to(&request, reply, &next, &cx);
        assert!(queue.written.is_empty() && !queue.writing);
        if !replaced {
            assert_eq!(
                press_in(&mut queue, &next, &[Code::Enter], &cx),
                ask(HomeRequest::Answer {
                    need: q.id.clone(),
                    seen: q.seen.clone(),
                    given: Given::One("pick-2".into()),
                })
            );
        }
    }
}

// [queue.changed] Escape during the read cancels this screen's edit.
#[test]
fn escape_can_cancel_an_unfinished_draft_read() {
    let q = unfinished();
    let home = home([q.clone()]);
    let cx = cx(WIDE);
    let mut queue = entered(&home);
    let request = HomeRequest::ReadAnswer {
        need: q.id,
        seen: q.seen,
    };
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &cx),
        ask(request.clone())
    );
    assert_eq!(press_in(&mut queue, &home, &[Code::Esc], &cx), Did::Done);
    let reply = answer_draft("North");
    queue.reply_to(&request, reply, &home, &cx);
    assert!(queue.written.is_empty() && !queue.writing);
    assert_eq!(
        press_in(&mut queue, &home, &[Code::Enter], &cx),
        ask(request)
    );
}

fn suspended(need: &Need) -> Need {
    Need {
        kind: NeedKind::CheckSession,
        text: "Open session".into(),
        reply: Reply::Pane,
        ..need.clone()
    }
}

// [queue.unsure] [queue.changed] The wrapper can renew a poll after the last one ended.
#[test]
fn a_suspended_question_keeps_its_draft_only_until_withdrawal_or_replacement() {
    let q = client_question();
    let live = home([q.clone()]);
    let away = home([suspended(&q)]);
    let replacement = home([Need {
        seen: "question-2".into(),
        ..q.clone()
    }]);
    for width in [PHONE, WIDE] {
        let cx = cx(width);
        for next in [&live, &replacement, &home([])] {
            let mut queue = entered(&live);
            assert_eq!(queue.paste("Canary", &live, &cx), Did::Done);
            queue.changed(&away, &cx);
            queue.changed(&away, &cx);
            let waiting = draw(&queue, &away, width);
            assert!(waiting.contains("Canary") && waiting.contains("Waiting for"));
            assert!(!waiting.contains("Which file?"));
            assert!(!queue.save().to_string().contains("Canary"));
            assert_eq!(queue.paste("2", &away, &cx), Did::Done);
            assert_eq!(press_in(&mut queue, &away, &[Code::Enter], &cx), Did::Done);
            queue.changed(next, &cx);
            if next == &live {
                assert!(draw(&queue, &live, width).contains("Canary2"));
                assert_eq!(
                    press_in(&mut queue, &live, &[Code::Enter], &cx),
                    ask(said(&q, "Canary2"))
                );
            } else {
                assert!(queue.written.is_empty());
                queue.changed(&live, &cx);
                assert!(!draw(&queue, &live, width).contains("Canary"));
            }
        }
    }
}

// [queue.next] [screen.letters] Claude Code's terminal choices have no text field.
// A new question and its poll renewal must leave typing in the prompt.
#[test]
fn a_second_client_question_leaves_the_prompt_with_its_writer() {
    let choices = |seen: &str, text: &str| Need {
        client: Some(Client::Claude),
        text: text.into(),
        seen: seen.into(),
        reply: Reply::One {
            answers: answers(&[("pick-1", "Yes"), ("pick-2", "No")]),
        },
        ..client_question()
    };
    for cols in [40, 60, 80] {
        let first = choices("question-1", "Save?");
        let next = choices("question-2", "Build?");
        let mut screen = at_the_queue((cols, 32), feed([first]));
        assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_000), ["name"]);
        typed(&mut screen, "Keep", 3_010, 25);
        screen.daemon(feed([next.clone()]), 3_150);
        screen.settle(3_500);
        assert!(in_queue(screen.frame(), "Build?").is_some());
        screen.input(Input::Paste(" my".into()), 3_550);
        screen.daemon(feed([suspended(&next)]), 3_600);
        typed(&mut screen, " draft", 3_620, 25);
        screen.daemon(feed([next]), 3_800);
        screen.settle(4_200);
        assert!(in_prompt(&mut screen, "Keep my draft"), "{cols}");
        assert!(
            !asked(&mut screen)
                .iter()
                .any(|req| matches!(req, HomeRequest::Answer { .. }))
        );
    }
}

// [queue.changed] A submit can reach the daemon while the wrapper renews
// the second form, before Home sees that its controls went away.
#[test]
fn a_refused_draft_survives_only_the_same_client_form() {
    let question = client_question();
    let live = home([question.clone()]);
    let away = home([suspended(&question)]);
    for width in [40, 60, 80] {
        let cx = cx(width);
        for refusal_first in [false, true] {
            let mut queue = entered(&live);
            queue.paste("Garden", &live, &cx);
            let Did::And(Then::Ask(to)) = press_in(&mut queue, &live, &[Code::Enter], &cx) else {
                panic!("no answer went out");
            };
            let refuse = |queue: &mut Queue, home: &Home| {
                let reply = HomeReply::Refused {
                    why: Refusal::Changed,
                    say: "It changed.".into(),
                };
                queue.reply_to(&to, reply, home, &cx);
            };
            if refusal_first {
                refuse(&mut queue, &live);
            }
            queue.changed(&away, &cx);
            if !refusal_first {
                refuse(&mut queue, &away);
            }
            queue.changed(&live, &cx);
            assert!(draw(&queue, &live, width).contains("Garden"));
            assert!(!queue.save().to_string().contains("Garden"));
            let next = home([Need {
                seen: "question-2".into(),
                ..question.clone()
            }]);
            queue.changed(&next, &cx);
            assert!(!draw(&queue, &next, width).contains("Garden"));
        }
    }
}

// [queue.changed] Even an Enter waiting on the last dictated words expires with the form.
#[test]
fn a_suspended_question_cancels_a_pending_voice_send() {
    let q = client_question();
    let live = home([q.clone()]);
    let away = home([suspended(&q)]);
    for next in [&away, &live] {
        let (mut queue, voice) = speaking(&live);
        press(&mut queue, &live, &[Code::Enter]);
        queue.changed(&away, &cx(WIDE));
        assert_eq!(hear(&mut queue, next, &voice, &[WORDS, OVER]), None);
        assert_eq!(answer_to(&queue, &q), "Settings and themes.");
    }
}

// [queue.unsure] [queue.person-answers] A dropped feed cannot vouch for an active form.
#[test]
fn a_stale_feed_hides_the_client_form_until_a_new_snapshot() {
    let q = client_question();
    for cols in [40, 80, 120] {
        let missed = vapor_proto::home::HomeChange {
            version: 99,
            ..Default::default()
        };
        let pause = vapor_proto::home::HomeChange {
            version: 1,
            needs: Some(vec![suspended(&q)]),
            ..Default::default()
        };
        for loss in [
            FromDaemon::Offline {
                words: "Disconnected".into(),
                stuck: false,
            },
            FromDaemon::Event(HomeEvent::Change(Box::new(missed))),
            FromDaemon::Event(HomeEvent::Change(Box::new(pause))),
            feed([suspended(&q)]),
        ] {
            let offline = matches!(loss, FromDaemon::Offline { .. });
            let mut screen = at_the_queue((cols, 32), feed([q.clone()]));
            screen.input(Input::Paste("Canary".into()), 3_000);
            assert!(in_queue(screen.frame(), "Canary").is_some());
            screen.daemon(loss, 3_100);
            assert!(in_queue(screen.frame(), "Which file?").is_none());
            assert!(in_queue(screen.frame(), "Canary").is_some());
            assert_eq!(answered(&mut screen, pressed(Code::Enter), 3_200), NONE);
            screen.input(Input::Paste("secret".into()), 3_300);
            screen.input(pressed(Code::Char('x')), 3_400);
            screen.settle(4_000);
            if offline {
                // The first delta on a new connection has no base, even with a matching number.
                let delta = vapor_proto::home::HomeChange {
                    version: 1,
                    needs: Some(vec![q.clone()]),
                    ..Default::default()
                };
                screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(delta))), 4_100);
                assert!(screen.effects().contains(&Effect::Reopen));
            }
            assert!(in_queue(screen.frame(), "Which file?").is_none());
            assert!(in_queue(screen.frame(), "Canarysecretx").is_some());
            assert!(
                !serde_json::to_string(&screen.save(None))
                    .unwrap()
                    .contains("secret")
            );
            assert_eq!(answered(&mut screen, pressed(Code::Enter), 5_000), NONE);
            screen.daemon(feed([q.clone()]), 6_000);
            assert!(in_queue(screen.frame(), "Canarysecretx").is_some());
            assert_eq!(answered(&mut screen, pressed(Code::Enter), 7_000), ["name"]);
        }
    }
}

// [queue.changed] Permissions lose their controls. An explicit request keeps its own draft.
#[test]
fn a_stale_feed_separates_a_permission_from_a_durable_question() {
    let mut screen = at_the_queue((80, 32), feed([name(), keys()]));
    screen.input(Input::Paste("Keep me".into()), 3_000);
    // Another session's suspended question waits for a pause in typing.
    let other = Need {
        id: "other".into(),
        ..suspended(&client_question())
    };
    screen.daemon(feed([name(), keys(), other]), 3_100);
    assert_eq!(screen.save(None).home.unwrap().needs.len(), 2);
    screen.daemon(
        FromDaemon::Offline {
            words: "Disconnected".into(),
            stuck: true,
        },
        4_000,
    );
    assert!(in_queue(screen.frame(), "Keep me").is_some());
    screen.input(pressed(Code::Down), 5_000);
    assert!(in_queue(screen.frame(), "Allow once").is_none());
    assert_eq!(answered(&mut screen, pressed(Code::Enter), 6_000), NONE);
    screen.daemon(feed([name(), keys()]), 7_000);
    screen.input(pressed(Code::Up), 8_000);
    assert!(in_queue(screen.frame(), "Keep me").is_some());
}

// [queue.changed]
#[test]
fn an_unsent_client_choice_has_no_saved_position_or_ticks() {
    let reply = Reply::Several {
        answers: answers(&[("0", "Docs"), ("1", "Tests")]),
    };
    let mut n = need("native-canary", "Private source", "What should go?", reply);
    n.seen = "question-private".into();
    let home = home([n]);
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Right, Code::Enter]);
    assert!(draw(&queue, &home, WIDE).contains("✓ Tests"));
    let saved = queue.save();
    assert!(!saved.to_string().contains("question-private"));
    assert!(!saved.to_string().contains("native-canary"));
    let mut restored = entered(&home);
    restored.restore(saved);
    assert!(restored.ticked.is_empty());
}

// [queue.first] [queue.person-answers] The same editor is used for a tool
// question and for vapor ask, including a custom answer beside several picks.
#[test]
fn a_pane_draft_keeps_the_choices_and_the_multiline_answer() {
    for client in vapor_proto::home::Client::ALL {
        for multi in [false, true] {
            let mut q = unfinished();
            q.client = Some(client);
            q.seen = "question-pane-1".into();
            let answers = answers(&[
                ("0", "Small"),
                ("1", "Large"),
                ("edit-draft", "Edit draft…"),
            ]);
            q.reply = if multi {
                Reply::Several { answers }
            } else {
                Reply::One { answers }
            };
            let home = home([q.clone()]);
            for width in [30, 36, 40, 60, 72, 80, 120, 160] {
                let mut queue = entered(&home);
                let cx = cx(width);
                let before = draw(&queue, &home, width);
                assert!(
                    before.contains("Small")
                        && before.contains("Large")
                        && before.contains("[Edit draft…]"),
                    "{before}"
                );
                let request = HomeRequest::ReadAnswer {
                    need: q.id.clone(),
                    seen: q.seen.clone(),
                };
                assert_eq!(
                    press_in(&mut queue, &home, &[Code::Enter], &cx),
                    ask(request.clone())
                );
                let reply = HomeReply::PaneDraft {
                    text: vapor_proto::home::AnswerDraft("North\nSecond 🧭".into()),
                    picks: if multi { vec![1] } else { vec![] },
                };
                queue.reply_to(&request, reply, &home, &cx);
                assert!(queue.writing && queue.sent.is_empty());
                assert!(!queue.save().to_string().contains("North"));
                press_in(&mut queue, &home, &[Code::Char('2'), Code::Esc], &cx);
                assert_eq!(press_in(&mut queue, &home, &[Code::Enter], &cx), Did::Done);
                let expected = if multi {
                    "Large\nNorth\nSecond 🧭2"
                } else {
                    "North\nSecond 🧭2"
                };
                assert_eq!(
                    press_in(&mut queue, &home, &[Code::Enter], &cx),
                    ask(said(&q, expected))
                );
            }
        }
    }
}

// [queue.answer-once] A write-in and checked options are one
// submission. Only its receipt may settle this version of the field.
#[test]
fn a_native_write_in_tracks_the_text_across_a_multiple_choice_submission() {
    for terminal in [true, false] {
        let mut q = unfinished();
        if terminal {
            q.seen = vapor_proto::below::terminal_version(1, 2, true);
        } else {
            q.id = "native-broker".into();
            q.seen = "question-pane-staged-123".into();
        }
        q.reply = Reply::Several {
            answers: answers(&[
                ("0", "Small"),
                ("1", "Large"),
                ("edit-draft", "Edit draft…"),
            ]),
        };
        let home = home([q.clone()]);
        let mut queue = entered(&home);
        let cx = cx(PHONE);
        let request = HomeRequest::ReadAnswer {
            need: q.id.clone(),
            seen: q.seen.clone(),
        };
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &cx),
            ask(request.clone())
        );
        queue.reply_to(
            &request,
            HomeReply::PaneDraft {
                text: vapor_proto::home::AnswerDraft("Custom".into()),
                picks: vec![0],
            },
            &home,
            &cx,
        );
        let given = Given::WithText {
            picks: vec![0],
            text: "Custom".into(),
        };
        let expected = HomeRequest::Answer {
            need: q.id.clone(),
            seen: q.seen.clone(),
            given,
        };
        assert_eq!(
            press_in(&mut queue, &home, &[Code::Enter], &cx),
            ask(expected)
        );
        assert!(
            queue
                .sent
                .iter()
                .any(|sent| sent.gave(&version(&q), "Custom"))
        );
        assert!(!queue.save().to_string().contains("Custom"));
    }
}
