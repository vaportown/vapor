// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::keys::Input;
use crate::layout::{Frame, What};
use crate::link::FromDaemon;
use crate::screen::{self, Effect, Screen};
use crate::view::Which;
use proptest::prelude::*;
use std::collections::HashSet;
use vapor_proto::home::{Answer, Client, HomeEvent, NeedKind, Outlook, Refusal};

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
        room: None,
        tiles: false,
        beside: None,
    }
}

fn answers(answers: &[(&str, &str)]) -> Vec<Answer> {
    let answers = answers.iter().map(|(id, label)| Answer {
        id: (*id).into(),
        label: (*label).into(),
        covers: None,
    });
    answers.collect()
}

fn need(id: &str, from: &str, text: &str, reply: Reply) -> Need {
    Need {
        id: id.into(),
        kind: NeedKind::Question,
        from: from.into(),
        client: Some(Client::Codex),
        session: Some(format!("{id}-session")),
        mission: None,
        text: text.into(),
        detail: None,
        reply,
        since: NOW - 240,
        seen: "1".into(),
    }
}

fn keys() -> Need {
    let text = "Run ./scripts/rotate-keys.sh --env staging --dry-run";
    let reply = Reply::One {
        answers: answers(&[("allow_once", "Allow once"), ("reject_once", "Reject")]),
    };
    need("keys", "Rotate the signing keys", text, reply)
}

fn store() -> Need {
    let text = "Which store should hold the counters?";
    let reply = Reply::One {
        answers: answers(&[("0", "Redis"), ("1", "Postgres"), ("other", "Other…")]),
    };
    need("store", "Add rate limits", text, reply)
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

/// `>` is the highlight, `_` the text cursor, `[ ]` the pill, and `|` stands before what is at
/// the right end.
fn draw(queue: &Queue, home: &Home, width: u16) -> String {
    let words = |pieces: &[Piece]| -> String {
        let words = pieces.iter().map(|piece| match piece {
            Piece::Text {
                text,
                tone: Tone::On,
                ..
            } => format!("[{}]", text.trim()),
            Piece::Text { text, .. } => text.clone(),
            Piece::Bar { .. } | Piece::Mark(_) => String::new(),
        });
        words.collect()
    };
    let rows = queue.lines(home, &cx(width)).into_iter().map(|line| {
        let mark = match (line.cursor, line.marked) {
            (Some(_), _) => '_',
            (None, true) => '>',
            (None, false) => ' ',
        };
        let right = words(&line.right);
        let bar = if right.is_empty() { "" } else { " |" };
        let row = format!("{mark}{}{bar}{right}", words(&line.left));
        row.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

fn first_row(queue: &Queue, home: &Home) -> String {
    let drawn = draw(queue, home, WIDE);
    drawn.lines().next().unwrap_or_default().to_owned()
}

fn press(queue: &mut Queue, home: &Home, codes: &[Code]) -> Did {
    let mut did = Did::Pass;
    for code in codes {
        did = queue.key(Key::plain(*code), home, &cx(WIDE));
    }
    did
}

/// Taps the first thing on screen that says this.
fn tap(queue: &mut Queue, home: &Home, words: &str) -> Did {
    let lines = queue.lines(home, &cx(WIDE));
    let hit = lines.iter().find_map(|line| {
        let mut pieces = line.left.iter().chain(&line.right);
        pieces.find_map(|piece| match piece {
            Piece::Text { text, tap, .. } if text.trim() == words => {
                tap.as_ref().or(line.tap.as_ref())
            }
            _ => None,
        })
    });
    queue.tap(hit.expect(words), home, &cx(WIDE))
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

#[test]
fn the_first_item_stands_with_its_answers_above_the_count_of_the_rest() {
    let home = home([keys(), store(), name(), login()]);
    let mut queue = entered(&home);
    let wide = "\
>Rotate the signing keys |Codex  waiting 4m
 Run ./scripts/rotate-keys.sh --env staging --dry-run
 [Allow once]   Reject    Later  | Open

 3 more need you";
    assert_eq!(draw(&queue, &home, WIDE), wide);
    let phone = "\
>Rotate the signing keys |4m
 Run ./scripts/rotate-keys.sh --env
     staging --dry-run

 [Allow once]   Reject    Later  | Open

 3 more need you";
    assert_eq!(draw(&queue, &home, PHONE), phone);

    press(&mut queue, &home, &[Code::Down, Code::Enter]);
    assert!(queue.open(), "it has the whole screen");
    let list = " 4 need you

>Rotate the signing keys |Codex  waiting 4m
 Run ./scripts/rotate-keys.sh --env staging --dry-run
 [Allow once]   Reject    Later  | Open

 Add rate limits |Codex  waiting 4m
 Which store should hold the counters?

 Name the new page |Codex  waiting 4m
 What should the page be called?

 Compare two libraries |Codex  waiting 4m
 Signed out. Sign in to continue. | Open";
    assert_eq!(draw(&queue, &home, WIDE), list);
    press(&mut queue, &home, &[Code::Down, Code::Down]);
    assert!(draw(&queue, &home, WIDE).contains("_Write an answer"));
    assert_eq!(press(&mut queue, &home, &[Code::Esc]), Did::Done);
    assert!(!queue.open());
    assert_eq!(draw(&Queue::default(), &Home::empty(), WIDE), "");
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
>Move the parser |4m
 Which one stays?

  Keep both

 [Use the new parser, and delete the]
 [old one with its tests]

  Neither    Later  | Open";
    assert_eq!(draw(&queue, &home, PHONE), phone);
}

#[test]
fn enter_sends_the_highlighted_answer_and_the_next_item_follows() {
    let all = home([keys(), store()]);
    let mut queue = entered(&all);
    let letter = queue.key(Key::plain(Code::Char('y')), &all, &cx(WIDE));
    assert_eq!(letter, Did::Pass, "letters go to the prompt");
    let reject = answer("keys", Given::One("reject_once".into()));
    assert_eq!(press(&mut queue, &all, &[Code::Right, Code::Enter]), reject);
    let next = "\
>Add rate limits |Codex  waiting 4m
 Which store should hold the counters?
 [Redis]   Postgres    Other…    Later  | Open";
    assert_eq!(draw(&queue, &all, WIDE), next);
    let redis = answer("store", Given::One("0".into()));
    let keys = [Code::Tab, Code::Tab, Code::Left, Code::Left, Code::Enter];
    assert_eq!(press(&mut queue, &all, &keys), redis);
    assert!(queue.lines(&all, &cx(WIDE)).is_empty());

    // An answer that got lost must not hide its item for good. Nobody may press a key by then,
    // so the loop has to know when to draw it again.
    let mut after = cx(WIDE);
    after.now += HIDE;
    assert!(!queue.lines(&all, &after).is_empty());
    assert_eq!(queue.changes_at(NOW), Some(after.now));
    assert_eq!(queue.changes_at(after.now), None);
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
>Name the new page |Codex  waiting 4m
 What should the page be called?
_Usage
  Later  | Open";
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
    for mut queue in [queue, typed] {
        press(&mut queue, &home, &[Code::Char('Q'), Code::Char('L')]);
        assert!(draw(&queue, &home, WIDE).ends_with("[Other…]   Later  | Open\n_SQL"));
        let sent = answer("store", Given::Text("SQL".into()));
        assert_eq!(press(&mut queue, &home, &[Code::Enter]), sent);
    }
}

#[test]
fn a_tap_takes_the_highlight_to_what_it_hit() {
    let home = home([keys(), store(), login()]);
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Down]);
    assert!(draw(&queue, &home, WIDE).ends_with(">2 more need you"));
    assert_eq!(tap(&mut queue, &home, "Rotate the signing keys"), Did::Done);
    assert!(first_row(&queue, &home).starts_with('>'));

    tap(&mut queue, &home, "2 more need you");
    tap(&mut queue, &home, "Add rate limits");
    assert!(draw(&queue, &home, WIDE).contains(">Add rate limits"));
    // This opens the field, and nothing goes out.
    assert_eq!(tap(&mut queue, &home, "Other…"), Did::Done);
    assert!(draw(&queue, &home, WIDE).contains("\n_"));
    let postgres = answer("store", Given::One("1".into()));
    assert_eq!(tap(&mut queue, &home, "Postgres"), postgres);
    let open = ask(HomeRequest::Open {
        session: "login-session".into(),
        from: None,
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
    let ticked = " · Docs   [✓ Tests]   Dismiss    Send    Later  | Open";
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
    assert!(draw(&queue, &home, WIDE).contains("✓ Unit tests    · Lint   [Other…]"));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), both);

    // "Send" is about everything on the screen too.
    let mut queue = entered(&home);
    press(&mut queue, &home, &own);
    press(&mut queue, &home, &[Code::Tab]);
    let drawn = " ✓ Unit tests    · Lint    Other…   [Send]   Later  | Open\n A";
    assert!(draw(&queue, &home, WIDE).contains(drawn));
    assert_eq!(press(&mut queue, &home, &[Code::Enter]), both);

    // Up leads from the field to the answers above it, and then away. Nothing gets lost.
    let mut queue = entered(&home);
    press(&mut queue, &home, &own);
    assert_eq!(press(&mut queue, &home, &[Code::Up]), Did::Done);
    assert!(draw(&queue, &home, WIDE).contains("[Other…]   Send    Later  | Open\n A"));
    assert_eq!(press(&mut queue, &home, &[Code::Up]), Did::Pass);
    queue.leave();
    let drawn = "[✓ Unit tests]   · Lint    Other…    Send    Later  | Open\n A";
    assert!(draw(&queue, &home, WIDE).contains(drawn));
}

#[test]
fn a_long_request_is_read_to_its_end_before_it_has_answers() {
    let mut long = keys();
    let lines: Vec<_> = (0..60).map(|n| format!("+ line {n}")).collect();
    long.detail = Some(lines.join("\n"));
    let home = home([long, store()]);
    let mut queue = entered(&home);
    let start = "\
>Rotate the signing keys |Codex  waiting 4m
 Run ./scripts/rotate-keys.sh --env staging --dry-run
 + line 0
 + line 1…
 [Show all]   Later  | Open

 1 more needs you";
    assert_eq!(draw(&queue, &home, WIDE), start);

    press(&mut queue, &home, &[Code::Enter]);
    assert!(queue.open());
    let allow = answer("keys", Given::One("allow_once".into()));
    let mut pages = 0;
    while press(&mut queue, &home, &[Code::Enter]) != allow {
        assert!(!draw(&queue, &home, WIDE).contains('['), "nothing to press");
        press(&mut queue, &home, &[Code::Down]);
        pages += 1;
    }
    assert_eq!(pages, 4, "61 rows, 19 at a time");

    // Other rows than those the person read, so they start again.
    let mut queue = entered(&home);
    press(&mut queue, &home, &[Code::Enter]);
    press(&mut queue, &home, &[Code::Down; 4]);
    assert!(draw(&queue, &home, WIDE).contains("[Allow once]"));
    assert!(draw(&queue, &home, PHONE).contains(">Run ./scripts"));
}

#[test]
fn later_puts_an_item_last_at_once() {
    let home = home([keys(), store()]);
    let mut queue = entered(&home);
    let later = |id: &str| ask(HomeRequest::Later { need: id.into() });
    let keys = [Code::Right, Code::Right, Code::Enter];
    assert_eq!(press(&mut queue, &home, &keys), later("keys"));
    assert!(first_row(&queue, &home).starts_with(">Add rate limits"));
    assert!(draw(&queue, &home, WIDE).ends_with("1 more needs you"));
    let keys = [Code::Right, Code::Right, Code::Right, Code::Enter];
    assert_eq!(press(&mut queue, &home, &keys), later("store"));
    assert!(first_row(&queue, &home).starts_with(">Rotate the signing keys"));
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
    let here = first_row(&queue, &home);
    assert!(here.starts_with(">Add rate limits"), "the highlight stays");
    queue.leave();
    assert!(first_row(&queue, &home).contains("Rotate the signing keys"));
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
    assert!(draw(&queue, &home, WIDE).contains("\n A\n"));
}

#[test]
fn what_arrives_does_not_change_what_the_person_does() {
    let mut now = home([name()]);
    let mut queue = entered(&now);
    press(&mut queue, &now, &[Code::Char('A')]);
    // A new item comes first in the queue. The highlight and the cursor stay.
    now.needs.insert(0, keys());
    queue.changed(&now, &cx(WIDE));
    press(&mut queue, &now, &[Code::Char('B')]);
    assert!(first_row(&queue, &now).starts_with(">Name the new page"));
    assert!(draw(&queue, &now, WIDE).contains("_AB"));
    // The question reads differently. The answer so far stays.
    now.needs[1].seen = "2".into();
    now.needs[1].text = "What should the tab be called?".into();
    queue.changed(&now, &cx(WIDE));
    assert!(draw(&queue, &now, WIDE).contains("_AB"));
    // Someone else answered it. The next one takes text too, but gets nothing by itself.
    now.needs = vec![Need {
        id: "other".into(),
        ..name()
    }];
    queue.changed(&now, &cx(WIDE));
    assert_eq!(press(&mut queue, &now, &[Code::Char('C')]), Did::Pass);
    press(&mut queue, &now, &[Code::Enter, Code::Char('D')]);
    assert!(draw(&queue, &now, WIDE).contains("_D"));
}

#[test]
fn the_highlight_comes_back_when_the_rest_is_gone() {
    let mut now = home([keys(), store()]);
    let mut queue = entered(&now);
    press(&mut queue, &now, &[Code::Down]);
    assert!(draw(&queue, &now, WIDE).ends_with(">1 more needs you"));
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
    assert!(draw(&queue, &before, WIDE).contains("\n A\n"));
    before.needs.remove(0);
    queue.changed(&before, &cx(WIDE));
    assert_eq!(queue.save(), Value::Object(serde_json::Map::new()));
}

// ---- On the whole screen ----

/// The place of these words on screen.
fn place(frame: &Frame, words: &str) -> Option<(u16, u16)> {
    frame.rows.iter().enumerate().find_map(|(row, line)| {
        let spot = line.spots.iter().find(
            |spot| matches!(&spot.what, What::Words(text, _) if text.as_str().trim() == words),
        )?;
        Some((spot.x + spot.width / 2, row as u16))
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

#[test]
fn a_new_item_ignores_enter_and_taps_for_a_moment() {
    for taps in [false, true] {
        let mut screen = Screen::new(screen::parts(), None, None);
        screen.resize(80, 30);
        screen.clock(NOW, 0);
        screen.daemon(feed([store()]), 1_000);
        screen.frame();
        screen.input(Input::Key(Key::plain(Code::Down)), 2_000);
        screen.frame();
        // Someone answered the question in its pane, and a command takes its place.
        screen.daemon(feed([keys()]), 3_000);
        let (col, row) = place(screen.frame(), "Allow once").unwrap();
        let mut answer = |ms| {
            let input = if taps {
                Input::Tap { col, row }
            } else {
                Input::Key(Key::plain(Code::Enter))
            };
            screen.input(input, ms);
            screen.frame();
            asked(&mut screen).len()
        };
        assert_eq!(answer(3_100), 0);
        assert_eq!(answer(3_399), 0);
        assert_eq!(answer(3_900), 1);
    }
}

#[derive(Debug, Clone)]
enum Act {
    Key(Code, bool),
    /// On one of the places in the queue that take a tap.
    Tap(usize),
    Wheel(i16),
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
        1 => proptest::sample::select(vec![
            Code::Tab, Code::Left, Code::Esc, Code::PageDown, Code::PageUp, Code::Home,
            Code::End, Code::Char('a'), Code::Char('y'), Code::Char(' '),
        ]),
    ];
    let items = proptest::collection::vec((0_usize..5, 0_usize..4), 0..5);
    prop_oneof![
        8 => (code, any::<bool>()).prop_map(|(code, shift)| Act::Key(code, shift)),
        4 => (0_usize..40).prop_map(Act::Tap),
        1 => (-3_i16..4).prop_map(Act::Wheel),
        2 => items.prop_map(Act::Feed),
        1 => (24_u16..100, 9_u16..40).prop_map(|(cols, rows)| Act::Resize(cols, rows)),
        6 => (0_u64..900).prop_map(Act::Wait),
    ]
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
    let labels: Vec<_> = labels.iter().map(|(id, label)| (&**id, &**label)).collect();
    let answers = answers(&labels);
    let reply = match (id + version) % 5 {
        0 | 1 => Reply::One { answers },
        2 => Reply::Several { answers },
        3 => Reply::Text,
        _ => Reply::Pane,
    };
    Need {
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

fn words(need: &Need) -> impl Iterator<Item = &str> {
    let detail = need.detail.iter().flat_map(|d| d.split_whitespace());
    need.text.split_whitespace().skip(1).chain(detail)
}

/// The words in the queue on screen.
fn on_screen(frame: &Frame) -> HashSet<String> {
    let rows = frame.rows.iter().filter(|row| row.which == Which::Queue);
    let spots = rows.flat_map(|row| &row.spots);
    let words = spots.filter_map(|spot| match &spot.what {
        What::Words(text, _) => Some(text.as_str().split_whitespace()),
        What::Bar { .. } | What::Mark(_) => None,
    });
    words.flatten().map(str::to_owned).collect()
}

/// Follows a person through these steps. The error says which rule an answer broke.
fn follow(acts: &[Act]) -> Result<(), String> {
    let mut screen = Screen::new(screen::parts(), None, None);
    screen.resize(80, 24);
    screen.clock(NOW, 0);
    let mut ms = 1_000;
    let mut queue: Vec<Need> = Vec::new();
    // Every word that was on screen so far, and since when those have been there that are there
    // right now.
    let (mut read, mut there) = (HashSet::new(), HashMap::new());
    let start = Act::Feed(vec![(0, 0), (1, 0)]);
    for act in std::iter::once(&start).chain(acts) {
        match act {
            Act::Key(code, shift) => {
                let shift = *shift && *code == Code::Tab;
                let key = Key {
                    shift,
                    ..Key::plain(*code)
                };
                screen.input(Input::Key(key), ms);
            }
            Act::Tap(n) => {
                let rows = screen.frame().rows.iter().enumerate();
                let rows = rows.filter(|(_, row)| row.which == Which::Queue);
                let spots = rows.flat_map(|(at, row)| {
                    let spots = row.spots.iter().filter(|spot| spot.tap.is_some());
                    spots.map(move |spot| (spot.x + spot.width / 2, at as u16))
                });
                let spots: Vec<_> = spots.collect();
                if let Some(&(col, row)) = spots.get(n % spots.len().max(1)) {
                    screen.input(Input::Tap { col, row }, ms);
                }
            }
            Act::Wheel(by) => screen.input(Input::Wheel { by: *by, col: 0 }, ms),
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
        for effect in screen.effects() {
            let Effect::Ask(number, HomeRequest::Answer { need, seen, given }) = effect else {
                continue;
            };
            if !matches!(act, Act::Key(Code::Enter, _) | Act::Tap(_)) {
                return Err(format!("{act:?} answered"));
            }
            let id: usize = need[1..].parse().unwrap();
            let asked = unique(id, seen.parse().unwrap());
            if let Some(word) = words(&asked).find(|word| !read.contains(*word)) {
                return Err(format!("{word} was never on screen"));
            }
            let end = words(&asked).last().and_then(|word| there.get(word));
            if end.is_none_or(|since| ms < since + 400) {
                return Err(format!("the end of {need} had only just come"));
            }
            let labels = match given {
                Given::One(answer) => vec![answer],
                Given::Several(answers) => answers,
                Given::Text(text) if text.trim().is_empty() => return Err("no answer".into()),
                Given::Text(_) => Vec::new(),
            };
            for label in labels {
                let label = format!("{id}v{seen}a{label}");
                if !there.contains_key(&label) {
                    return Err(format!("{label} was not on screen"));
                }
            }
            // The daemon takes the item away, refuses, or gets lost.
            let refused = HomeReply::Refused {
                why: Refusal::Changed,
                say: "It changed.".into(),
            };
            match number % 3 {
                0 => {
                    queue.retain(|item| item.id != need);
                    screen.daemon(FromDaemon::Reply(number, HomeReply::Done), ms);
                    screen.daemon(feed(queue.clone()), ms);
                }
                1 => screen.daemon(FromDaemon::Reply(number, refused), ms),
                _ => {}
            }
        }
        let now = on_screen(screen.frame());
        read.extend(now.iter().cloned());
        let since = |word: String| {
            let at = there.get(&word).copied().unwrap_or(ms);
            (word, at)
        };
        there = now.into_iter().map(since).collect();
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    // Whatever arrives and whatever the person presses, an answer goes out only by Enter or a
    // tap, for words that were all on screen and stood still, and it says what was on screen.
    #[test]
    fn only_what_was_on_screen_is_answered(acts in proptest::collection::vec(act(), 1..60)) {
        prop_assert_eq!(follow(&acts).map_err(|why| format!("{why}, after {acts:?}")), Ok(()));
    }
}
