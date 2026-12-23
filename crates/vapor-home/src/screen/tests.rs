// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::grid::Safe;
use crate::layout::What;
use crate::view::Tap;
use proptest::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use vapor_proto::home::{HomeChange, Login, LoginState, NeedKind, Reply};

/// A part that shows one row for each item and writes down what reaches it.
#[derive(Default)]
struct Fake {
    items: Vec<&'static str>,
    at: usize,
    open: bool,
    heard: Vec<String>,
    /// What it answers to the next key, tap, or reply. It passes on keys otherwise.
    next: Option<Did>,
    /// Shows the queue of the daemon in place of its own items.
    needs: bool,
    /// Rows of words under each item that its answer is about.
    asks: usize,
    /// When its rows change by themselves.
    changes: Option<Secs>,
    /// Rows that say more about each of its items.
    more: usize,
}

#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Fake>>);

impl Shared {
    fn heard(&self) -> Vec<String> {
        std::mem::take(&mut self.0.borrow_mut().heard)
    }

    fn answer(&self, did: Did) {
        self.0.borrow_mut().next = Some(did);
    }

    fn show(&self, items: &[&'static str]) {
        self.0.borrow_mut().items = items.to_vec();
    }
}

struct FakePart {
    name: &'static str,
    shared: Shared,
}

impl FakePart {
    fn keys(&self, home: &Home) -> Vec<String> {
        let fake = self.shared.0.borrow();
        if fake.needs {
            home.needs.iter().map(|n| n.id.clone()).collect()
        } else {
            fake.items.iter().map(|i| (*i).to_owned()).collect()
        }
    }

    fn note(&self, what: String) {
        self.shared.0.borrow_mut().heard.push(what);
    }

    fn hear(&self, what: String) -> Option<Did> {
        self.note(what);
        self.shared.0.borrow_mut().next.take()
    }
}

impl Part for FakePart {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let prompt = self.name == "prompt";
        let fake = self.shared.0.borrow();
        let mut rows: Vec<Line> = self
            .keys(home)
            .into_iter()
            .enumerate()
            .flat_map(|(i, key)| {
                let mut item = vec![Line {
                    marked: cx.focused && i == fake.at,
                    cursor: (prompt && cx.focused && i == fake.at).then_some(0),
                    tap: Some(Tap(key.clone())),
                    ..Line::new(key.clone(), vec![Piece::new(Tone::Title, &*key)])
                }];
                item.extend((0..fake.asks).map(|n| Line {
                    asks: true,
                    ..Line::new(
                        &*key,
                        vec![Piece::new(Tone::Text, format!("{key} asks {n}"))],
                    )
                }));
                if fake.asks > 0 {
                    let allow =
                        Piece::tap(Tone::Text, format!(" Allow {key} "), format!("allow {key}"));
                    item.push(Line::new(&*key, vec![allow]));
                }
                item
            })
            .collect();
        if prompt {
            rows.push(Line::blank());
            rows.push(Line::new(
                CHOICE,
                vec![Piece::tap(Tone::Dim, "Claude  Opus", "choice")],
            ));
        }
        rows
    }

    fn key(&mut self, key: Key, home: &Home, _cx: &Cx) -> Did {
        let last = self.keys(home).len().saturating_sub(1);
        {
            let mut fake = self.shared.0.borrow_mut();
            match key.code {
                Code::Up if fake.at > 0 => {
                    fake.at -= 1;
                    return Did::Done;
                }
                Code::Down if fake.at < last => {
                    fake.at += 1;
                    return Did::Done;
                }
                _ => {}
            }
        }
        let default = if self.name == "prompt" && key.letter().is_some() {
            Did::Done
        } else {
            Did::Pass
        };
        self.hear(format!("{:?}", key.code)).unwrap_or(default)
    }

    fn tap(&mut self, tap: &Tap, _home: &Home, _cx: &Cx) -> Did {
        self.hear(format!("tap {}", tap.0)).unwrap_or(Did::Done)
    }

    fn paste(&mut self, text: &str, _home: &Home, _cx: &Cx) -> Did {
        if self.name != "prompt" {
            return Did::Pass;
        }
        self.hear(format!("paste {text}")).unwrap_or(Did::Done)
    }

    fn enter(&mut self, from: From, home: &Home, _cx: &Cx) {
        let last = self.keys(home).len().saturating_sub(1);
        self.shared.0.borrow_mut().at = if from == From::Above { 0 } else { last };
        self.note(format!("enter {from:?}"));
    }

    fn leave(&mut self) {
        self.note("leave".into());
    }

    fn open(&self) -> bool {
        self.shared.0.borrow().open
    }

    fn reply(&mut self, reply: HomeReply, _home: &Home, _cx: &Cx) -> Did {
        self.hear(format!("{reply:?}")).unwrap_or(Did::Done)
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, cx: &Cx) -> Did {
        if let HomeRequest::Open { session, .. } = to {
            self.note(format!("about {session}"));
        }
        self.reply(reply, home, cx)
    }

    fn preview(&self, key: &str, home: &Home, _cx: &Cx) -> Vec<Line> {
        if !self.keys(home).iter().any(|own| own == key) {
            return Vec::new();
        }
        let row = |n| {
            let words = format!("{key} more {n}");
            let tap = format!("more {key}");
            Line::new(key, vec![Piece::tap(Tone::Text, words, tap)])
        };
        (0..self.shared.0.borrow().more).map(row).collect()
    }

    fn changes_at(&self, _now: Secs) -> Option<Secs> {
        self.shared.0.borrow().changes
    }

    fn save(&self) -> serde_json::Value {
        self.name.into()
    }

    fn restore(&mut self, saved: serde_json::Value) {
        self.note(format!("restore {saved}"));
    }
}

struct Stage {
    screen: Screen,
    parts: Vec<Shared>,
    /// The newest change that the daemon sent.
    version: u64,
}

const PROMPT: usize = 0;
const QUEUE: usize = 1;
const SESSIONS: usize = 2;
const MISSIONS: usize = 3;
const SETUP: usize = 4;
const USAGE: usize = 5;

/// Login set up, one mission, and an empty queue.
fn home() -> Home {
    let mut home = Home::empty();
    home.version = 1;
    home.usage.outlook = Outlook::NoneUsable;
    home.usage.logins.push(Login {
        id: "claude-1".into(),
        client: vapor_proto::home::Client::Claude,
        name: "Work".into(),
        plan: None,
        state: LoginState::Ready,
        windows: Vec::new(),
        speed: None,
        usual_speed: None,
        sessions: 0,
        read: None,
        trouble: None,
        to_claim: 0,
        claim_by: None,
        claims_itself: false,
        sign_in_expires: None,
        changed: None,
        week: None,
        day: None,
    });
    home
}

fn need(id: &str, text: &str) -> vapor_proto::home::Need {
    vapor_proto::home::Need {
        id: id.into(),
        kind: NeedKind::Permission,
        from: "Rotate the keys".into(),
        client: None,
        session: None,
        mission: None,
        text: text.into(),
        detail: None,
        reply: Reply::Pane,
        since: 0,
        seen: "1".into(),
    }
}

impl Stage {
    fn empty() -> Self {
        let parts: Vec<Shared> = (0..6).map(|_| Shared::default()).collect();
        let boxed = std::array::from_fn(|i| {
            Box::new(FakePart {
                name: NAMES[i],
                shared: parts[i].clone(),
            }) as Box<dyn Part>
        });
        parts[PROMPT].show(&["text"]);
        let mut screen = Screen::new(boxed, None, Some("block-7".into()));
        screen.resize(80, 24);
        screen.frame();
        Self {
            screen,
            parts,
            version: 1,
        }
    }

    /// Everything has something to show, and all of it has stood still for a while.
    fn new() -> Self {
        let mut stage = Self::empty();
        stage.parts[QUEUE].0.borrow_mut().needs = true;
        stage.parts[SESSIONS].show(&["count"]);
        stage.parts[MISSIONS].show(&["missions"]);
        stage.parts[USAGE].show(&["one", "two"]);
        stage.event(HomeEvent::All(Box::new(home())), 0);
        stage.screen.frame();
        for part in &stage.parts {
            part.heard();
        }
        stage
    }

    /// The lists have 60 columns. The other 60 show more about everything but the prompt and
    /// the logins.
    fn wide() -> Self {
        let mut stage = Self::new();
        stage.parts[SESSIONS].show(&["alpha", "beta"]);
        for part in [QUEUE, SESSIONS, MISSIONS] {
            stage.parts[part].0.borrow_mut().more = 40;
        }
        stage.parts[QUEUE].0.borrow_mut().asks = 1;
        stage.screen.side.from = Some(60);
        stage.screen.resize(120, 24);
        stage.screen.frame();
        stage
    }

    fn event(&mut self, event: HomeEvent, ms: u64) {
        self.screen.daemon(FromDaemon::Event(event), ms);
    }

    fn needs(&mut self, version: u64, needs: Vec<vapor_proto::home::Need>, ms: u64) {
        self.version = version;
        let change = HomeChange {
            version,
            needs: Some(needs),
            ..HomeChange::default()
        };
        self.event(HomeEvent::Change(Box::new(change)), ms);
    }

    fn press(&mut self, code: Code, ms: u64) {
        self.screen.input(Input::Key(Key::plain(code)), ms);
    }

    fn ctrl(&mut self, letter: char, ms: u64) {
        let key = Key {
            ctrl: true,
            ..Key::plain(Code::Char(letter))
        };
        self.screen.input(Input::Key(key), ms);
    }

    fn text(&mut self) -> Vec<String> {
        let theme = crate::theme::Theme::default();
        let rows = self.screen.rows;
        crate::paint::Canvas::new(self.screen.frame(), rows, &theme)
            .grid
            .text()
            .lines()
            .map(|row| row.trim_end_matches('▕').trim_end().to_owned())
            .collect()
    }

    fn row(&mut self, text: &str) -> u16 {
        let at = self.text().iter().position(|r| r.contains(text));
        at.unwrap_or_else(|| panic!("no {text:?} in {:#?}", self.text())) as u16
    }

    fn tap(&mut self, text: &str, ms: u64) {
        let row = self.row(text);
        self.screen.input(Input::Tap { col: 4, row }, ms);
    }

    /// The pointer comes to this item in the lists.
    fn point(&mut self, which: Which, key: &str, ms: u64) {
        let item = (Region::Main, which, key);
        let mut rows = self.screen.frame().rows.iter();
        let row = rows.find(|row| row.item() == item).unwrap().y;
        self.screen.input(Input::Point { col: 4, row }, ms);
    }

    /// The words beside the lists in this row.
    fn beside_at(&mut self, row: usize) -> String {
        let row: String = self.text()[row].chars().skip(60).collect();
        row.trim().to_owned()
    }

    fn beside(&mut self) -> String {
        self.beside_at(1)
    }

    fn act(&mut self, act: Act, ms: u64) {
        const ITEMS: [&str; 4] = ["a", "b", "c", "d"];
        self.screen.ms = ms;
        match act {
            Act::Input(input) => self.screen.input(input, ms),
            Act::Needs(n) => {
                let needs = ITEMS[..n].iter().map(|i| need(i, "ls")).collect();
                self.needs(self.version + 1, needs, ms);
            }
            Act::Away(stuck) => self.screen.daemon(away("Lost.", stuck), ms),
            Act::Learned => self.screen.learned(ms),
            Act::Resize(cols, rows) => self.screen.resize(cols, rows),
            Act::Open(part, open) => {
                self.parts[part].0.borrow_mut().open = open;
                self.screen.stale = true;
            }
            Act::Show(part, items) => {
                if part != PROMPT {
                    self.parts[part].show(&ITEMS[..items.min(4)]);
                    self.screen.stale = true;
                }
            }
            Act::Wait(_) => self.screen.settle(ms),
        }
    }
}

// [screen.rows]
#[test]
fn the_parts_stand_in_their_order_and_an_empty_one_takes_no_row() {
    let mut stage = Stage::new();
    let words = |stage: &mut Stage| {
        let rows = stage.text().into_iter().map(|row| row.trim().to_owned());
        rows.filter(|row| !row.is_empty()).collect::<Vec<_>>()
    };
    let rows = ["▎ text", "Claude  Opus", "count", "missions", "one", "two"];
    assert_eq!(words(&mut stage), rows);
    stage.needs(2, vec![need("a", "ls")], 1_000);
    assert_eq!(words(&mut stage)[1..4], ["Claude  Opus", "a", "count"]);
}

// [screen.letters]
#[test]
fn letters_and_pasted_text_reach_the_prompt_from_anywhere() {
    let mut stage = Stage::new();
    stage.press(Code::Down, 1_000);
    stage.press(Code::Down, 1_000);
    assert_eq!(stage.screen.focus, Which::Missions);
    stage.parts[PROMPT].heard();
    stage.press(Code::Char('x'), 1_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
    assert_eq!(stage.parts[PROMPT].heard(), ["enter Below", "Char('x')"]);
    assert_eq!(stage.parts[MISSIONS].heard().last().unwrap(), "leave");

    stage.press(Code::Down, 1_000);
    stage.screen.input(Input::Paste("a\nb".into()), 1_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
    assert_eq!(stage.parts[PROMPT].heard().last().unwrap(), "paste a\nb");

    // A part that takes text keeps the letter.
    stage.press(Code::Down, 1_000);
    stage.parts[SESSIONS].answer(Did::Done);
    stage.press(Code::Char('y'), 1_000);
    assert_eq!(stage.screen.focus, Which::Sessions);
}

#[test]
fn arrows_walk_through_the_parts_that_show_something() {
    let mut stage = Stage::new();
    let mut at = |code| {
        stage.press(code, 1_000);
        stage.screen.focus
    };
    // The queue is empty, so there is nothing to stop at.
    assert_eq!(at(Code::Down), Which::Sessions);
    assert_eq!(at(Code::Down), Which::Missions);
    assert_eq!(at(Code::Down), Which::Usage);
    assert_eq!(at(Code::Down), Which::Usage, "the second row of usage");
    assert_eq!(at(Code::Down), Which::Usage, "the end");
    assert_eq!(at(Code::Up), Which::Usage);
    assert_eq!(at(Code::Up), Which::Missions);
    assert_eq!(at(Code::Esc), Which::Prompt);
    assert_eq!(at(Code::Up), Which::Prompt);
}

#[test]
fn enter_twice_is_enter_once() {
    let mut stage = Stage::new();
    let enters = |stage: &Stage| {
        let heard = stage.parts[PROMPT].heard();
        heard.iter().filter(|h| *h == "Enter").count()
    };
    stage.press(Code::Enter, 1_000);
    stage.press(Code::Enter, 1_100);
    stage.press(Code::Enter, 1_499);
    assert_eq!(enters(&stage), 1, "a key that is held down repeats");
    stage.press(Code::Enter, 1_899);
    assert_eq!(enters(&stage), 1);
    // A letter between them shows that the second one is meant.
    stage.press(Code::Char('x'), 1_950);
    stage.press(Code::Enter, 1_960);
    assert_eq!(enters(&stage), 1);
}

// [screen.guard]
#[test]
fn enter_cannot_answer_a_question_that_just_came() {
    let mut stage = Stage::new();
    stage.needs(2, vec![need("a", "ls"), need("b", "rm")], 1_000);
    stage.screen.frame();
    stage.press(Code::Down, 5_000);
    assert_eq!(stage.screen.focus, Which::Queue);
    stage.parts[QUEUE].heard();

    // The person moved there, so Enter counts at once.
    stage.press(Code::Enter, 5_010);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);

    // The first question is answered elsewhere, and the next one takes its place.
    stage.needs(3, vec![need("b", "rm")], 6_000);
    stage.screen.frame();
    stage.press(Code::Enter, 6_200);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0]);
    stage.press(Code::Char('x'), 6_300);
    stage.press(Code::Down, 6_310);
    stage.parts[QUEUE].heard();
    stage.press(Code::Enter, 6_390);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0], "still too soon");
    stage.press(Code::Enter, 6_800);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);
}

// [screen.guard]
#[test]
fn a_question_that_comes_in_before_the_next_one_takes_no_enter() {
    let mut stage = Stage::new();
    stage.needs(2, vec![need("a", "ls"), need("b", "rm")], 1_000);
    stage.press(Code::Down, 2_000);
    stage.needs(
        3,
        vec![need("a", "ls"), need("new", "dd"), need("b", "rm")],
        3_000,
    );
    // The person means the one that stood there before.
    stage.press(Code::Down, 3_050);
    stage.parts[QUEUE].heard();
    stage.press(Code::Enter, 3_100);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0]);
    stage.press(Code::Enter, 3_500);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);
}

// [queue.show-all]
#[test]
fn a_question_behind_an_edge_comes_into_view_before_it_takes_an_answer() {
    let mut stage = Stage::new();
    stage.parts[QUEUE].0.borrow_mut().asks = 4;
    stage.screen.resize(80, 12);
    stage.needs(
        2,
        vec![need("a", "ls"), need("b", "rm"), need("c", "dd")],
        1_000,
    );
    stage.press(Code::Down, 2_000);
    stage.parts[QUEUE].heard();
    let shows = |stage: &mut Stage, words: &str| stage.text().concat().contains(words);

    // The wheel leaves the answer in view, without the words above it.
    stage.screen.input(Input::Wheel { by: 3, col: 0 }, 3_000);
    assert!(!shows(&mut stage, "a asks 0"));
    stage.tap("Allow a", 4_000);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0]);
    assert!(shows(&mut stage, "a asks 0"));
    stage.tap("Allow a", 4_100);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0], "it has just moved");
    stage.tap("Allow a", 4_500);
    assert_eq!(stage.parts[QUEUE].heard(), ["tap allow a"]);

    // The title is in view, but not all of the words under it.
    stage.press(Code::Down, 5_000);
    stage.screen.input(Input::Wheel { by: -3, col: 0 }, 5_500);
    assert!(shows(&mut stage, "b asks 0") && !shows(&mut stage, "Allow b"));
    stage.press(Code::Enter, 6_000);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0]);
    assert!(shows(&mut stage, "Allow b"));
    stage.press(Code::Enter, 6_400);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);

    // On another width the words have other rows, so the wheel's place means nothing.
    stage.screen.input(Input::Wheel { by: 9, col: 0 }, 7_000);
    assert!(!shows(&mut stage, "b asks 0"));
    stage.screen.resize(80, 11);
    assert!(!shows(&mut stage, "b asks 0"));
    stage.screen.resize(60, 11);
    assert!(shows(&mut stage, "b asks 0"));
}

#[test]
fn the_screen_holds_still_after_a_key_but_a_reply_comes_at_once() {
    let mut stage = Stage::new();
    stage.press(Code::Char('x'), 1_000);
    stage.needs(2, vec![need("a", "ls")], 1_100);
    assert!(stage.screen.home.needs.is_empty());
    assert_eq!(stage.screen.wake_at(), Some(1_400));
    // Another key makes it wait longer.
    stage.press(Code::Char('y'), 1_300);
    stage.screen.settle(1_400);
    assert!(stage.screen.home.needs.is_empty());
    assert_eq!(stage.screen.wake_at(), Some(1_700));
    stage.screen.settle(1_700);
    assert_eq!(stage.screen.home.needs.len(), 1);
    assert_eq!(stage.screen.wake_at(), None);

    stage.parts[PROMPT].answer(Did::And(Then::Ask(HomeRequest::Later { need: "a".into() })));
    stage.press(Code::Enter, 2_000);
    let effects = stage.screen.effects();
    let [Effect::Ask(number, _)] = effects[..] else {
        panic!("{effects:?}");
    };
    stage.parts[PROMPT].heard();
    let reply = FromDaemon::Reply(number, HomeReply::Done);
    stage.screen.daemon(reply.clone(), 2_010);
    assert_eq!(stage.parts[PROMPT].heard(), ["Done"]);
    stage.screen.daemon(reply, 2_020);
    assert_eq!(stage.parts[PROMPT].heard(), [""; 0], "only once");
}

#[test]
fn a_tap_opens_what_stood_there_and_not_what_just_moved_in() {
    let mut stage = Stage::new();
    stage.tap("missions", 1_000);
    assert_eq!(stage.screen.focus, Which::Missions);
    assert_eq!(
        stage.parts[MISSIONS].heard(),
        ["enter Above", "tap missions"]
    );
    // The second half of a double tap.
    stage.tap("missions", 1_100);
    assert_eq!(stage.parts[MISSIONS].heard(), [""; 0]);
    stage.tap("missions", 1_500);
    assert_eq!(stage.parts[MISSIONS].heard(), ["tap missions"]);

    // A question arrives and pushes everything down.
    stage.needs(2, vec![need("a", "ls")], 3_000);
    stage.tap("count", 3_100);
    assert_eq!(stage.parts[SESSIONS].heard(), [""; 0]);
    stage.tap("count", 3_600);
    assert_eq!(stage.parts[SESSIONS].heard(), ["enter Below", "tap count"]);

    // The prompt and its board never wait.
    stage.tap("Claude  Opus", 3_610);
    stage.tap("Claude  Opus", 3_620);
    let heard = stage.parts[PROMPT].heard();
    assert_eq!(heard.iter().filter(|h| *h == "tap choice").count(), 2);
}

#[test]
fn quitting_takes_two_presses_in_a_row() {
    let mut stage = Stage::new();
    stage.parts[PROMPT].answer(Did::Done);
    stage.ctrl('c', 1_000);
    assert!(
        !stage.text().concat().contains("quit"),
        "it cleared the prompt"
    );
    stage.ctrl('c', 1_010);
    assert!(
        stage
            .text()
            .concat()
            .contains("Press Ctrl+C again to quit.")
    );
    stage.press(Code::Char('x'), 1_020);
    assert!(!stage.text().concat().contains("quit"));
    stage.ctrl('c', 1_030);
    assert_eq!(stage.screen.effects(), []);
    stage.ctrl('c', 1_040);
    assert_eq!(stage.screen.effects(), [Effect::End(Exit::Quit)]);
}

#[test]
fn words_take_the_place_of_the_choice_line_until_the_next_key() {
    let mut stage = Stage::new();
    let row = stage.row("Claude  Opus");
    stage.parts[PROMPT].answer(Did::And(Then::Say("Nothing to start.".into())));
    stage.press(Code::Enter, 1_000);
    assert_eq!(stage.row("Nothing to start."), row);
    stage.press(Code::Char('x'), 1_010);
    assert_eq!(stage.row("Claude  Opus"), row);

    // Words that a reply brings can be read, also while the person types on.
    stage.parts[PROMPT].answer(Did::And(Then::Ask(HomeRequest::Later { need: "a".into() })));
    stage.press(Code::Tab, 2_000);
    let Some(Effect::Ask(number, _)) = stage.screen.effects().pop() else {
        panic!();
    };
    stage.parts[PROMPT].answer(Did::And(Then::Say("Claude is signed out.".into())));
    stage
        .screen
        .daemon(FromDaemon::Reply(number, HomeReply::Done), 2_100);
    stage.press(Code::Char('x'), 2_200);
    assert_eq!(stage.row("Claude is signed out."), row);
    stage.press(Code::Char('x'), 3_200);
    assert_eq!(stage.row("Claude  Opus"), row);
}

#[test]
fn long_words_never_push_the_highlight_out_of_view() {
    let mut stage = Stage::new();
    stage.parts[SESSIONS].show(&["s1", "s2"]);
    let long = "The provider said no. ".repeat(40);
    stage.screen.daemon(away(&long, true), 1_000);
    stage.parts[SESSIONS].answer(Did::And(Then::Say(long)));
    stage.ctrl('f', 2_000);
    for (cols, rows) in [(20, 8), (30, 24), (80, 24), (160, 12)] {
        stage.screen.resize(cols, rows);
        let text = stage.text();
        assert!(text.iter().any(|row| row.ends_with("s1")), "{text:#?}");
    }
    stage.screen.resize(80, 24);
    let words = stage.text().into_iter().filter(|row| row.contains("said"));
    assert_eq!(words.count(), 16, "a third of the rows each");
}

#[test]
fn requests_say_which_block_asks_and_only_the_newest_search_counts() {
    let mut stage = Stage::new();
    let open = HomeRequest::Open {
        session: "s".into(),
        from: None,
    };
    stage.parts[PROMPT].answer(Did::And(Then::Ask(open)));
    stage.press(Code::Tab, 1_000);
    let effects = stage.screen.effects();
    let [Effect::Ask(_, HomeRequest::Open { from, .. })] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(from.as_deref(), Some("block-7"));

    let find = |words: &str| {
        Did::And(Then::Ask(HomeRequest::FindClosed {
            words: words.into(),
        }))
    };
    let mut numbers = Vec::new();
    for words in ["l", "lo"] {
        stage.parts[PROMPT].answer(find(words));
        stage.press(Code::Tab, 2_000);
        if let Some(Effect::Ask(number, _)) = stage.screen.effects().pop() {
            numbers.push(number);
        }
    }
    stage.parts[PROMPT].heard();
    let found = || HomeReply::Found {
        sessions: Vec::new(),
        chapters: Vec::new(),
    };
    stage
        .screen
        .daemon(FromDaemon::Reply(numbers[0], found()), 2_010);
    assert_eq!(stage.parts[PROMPT].heard(), [""; 0]);
    stage
        .screen
        .daemon(FromDaemon::Reply(numbers[1], found()), 2_020);
    assert_eq!(stage.parts[PROMPT].heard().len(), 1);
}

#[test]
fn a_reply_says_what_it_answers() {
    let mut stage = Stage::new();
    let mut numbers = Vec::new();
    for session in ["a", "b"] {
        let open = HomeRequest::Open {
            session: session.into(),
            from: None,
        };
        stage.parts[PROMPT].answer(Did::And(Then::Ask(open)));
        stage.press(Code::Tab, 1_000);
        if let Some(Effect::Ask(number, _)) = stage.screen.effects().pop() {
            numbers.push(number);
        }
    }
    stage.parts[PROMPT].heard();
    // The second answer comes first.
    for number in [numbers[1], numbers[0]] {
        let reply = FromDaemon::Reply(number, HomeReply::Done);
        stage.screen.daemon(reply, 1_010);
    }
    let heard = stage.parts[PROMPT].heard();
    assert_eq!(heard, ["about b", "Done", "about a", "Done"]);
}

#[test]
fn a_missing_change_opens_the_feed_again_once() {
    let mut stage = Stage::new();
    stage.needs(3, vec![need("a", "ls")], 1_000);
    stage.needs(4, vec![need("a", "ls")], 1_000);
    assert_eq!(stage.screen.effects(), [Effect::Reopen]);
    let mut all = home();
    all.version = 9;
    stage.event(HomeEvent::All(Box::new(all)), 1_010);
    stage.needs(10, vec![need("a", "ls")], 1_020);
    assert_eq!(stage.screen.effects(), []);
    assert_eq!(stage.screen.home.needs.len(), 1);
}

#[test]
fn rows_change_by_themselves_with_the_minute_or_when_a_part_says_so() {
    let mut stage = Stage::new();
    stage.screen.clock(600 + 15, 0);
    assert_eq!(stage.screen.changes_in(), 45);
    stage.parts[QUEUE].0.borrow_mut().changes = Some(600 + 20);
    stage.parts[USAGE].0.borrow_mut().changes = Some(600 + 90);
    assert_eq!(stage.screen.changes_in(), 5);
    // What was due by now is on screen, or the loop would never sleep again.
    stage.screen.clock(600 + 20, 0);
    assert_eq!(stage.screen.changes_in(), 40);
}

#[test]
fn someone_new_starts_at_the_button_and_ends_at_the_prompt() {
    let mut stage = Stage::empty();
    for part in [SESSIONS, MISSIONS, USAGE] {
        stage.parts[part].show(&["one"]);
    }
    let away = away("The daemon isn't installed.", true);
    stage.screen.daemon(away, 5);
    let words = "▎ text   Claude  Opus   The daemon isn't installed.";
    assert_eq!(stage.text().concat().trim(), words);

    // The daemon never ran, but setup knows this computer and says what to do.
    stage.parts[SETUP].show(&["Add Claude Code"]);
    stage.screen.learned(10);
    let button = "   text ▎ Add Claude Code";
    assert_eq!(stage.text().concat(), button);
    // It works before the daemon does.
    stage.press(Code::Enter, 1_000);
    assert_eq!(stage.parts[SETUP].heard(), ["enter Above", "Enter"]);

    // The first answer of the daemon agrees, and it has no usage to show.
    let mut new = Home::empty();
    new.version = 1;
    for part in [SESSIONS, MISSIONS] {
        stage.parts[part].show(&[]);
    }
    stage.event(HomeEvent::All(Box::new(new)), 2_000);
    assert_eq!(stage.text().concat(), button);

    stage.event(HomeEvent::All(Box::new(home())), 3_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
    assert!(stage.text().concat().contains("Claude  Opus"));
    assert!(stage.text().concat().contains("one"));
}

#[test]
fn setup_never_takes_the_highlight_from_someone_who_did_something() {
    let mut stage = Stage::empty();
    stage.press(Code::Char('x'), 10);
    stage.parts[SETUP].show(&["Add Claude Code"]);
    stage.screen.learned(1_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
    stage.press(Code::Down, 2_000);
    assert_eq!(stage.screen.focus, Which::Setup);
    // What it asks later is no reason to move someone who has a login.
    let mut stage = Stage::new();
    stage.parts[SETUP].show(&["Install the service"]);
    stage.screen.learned(1_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
}

#[test]
fn a_part_with_nothing_left_gives_the_highlight_back() {
    let mut stage = Stage::new();
    stage.needs(2, vec![need("a", "ls")], 1_000);
    stage.press(Code::Down, 2_000);
    assert_eq!(stage.screen.focus, Which::Queue);
    stage.needs(3, Vec::new(), 3_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
}

#[test]
fn an_open_list_has_the_screen_under_the_prompt() {
    let mut stage = Stage::new();
    stage.parts[SESSIONS].show(&["count", "s1", "s2"]);
    stage.parts[SESSIONS].answer(Did::Done);
    stage.ctrl('f', 1_000);
    stage.parts[SESSIONS].0.borrow_mut().open = true;
    assert_eq!(stage.screen.focus, Which::Sessions);
    assert_eq!(
        stage.text()[..7],
        [
            "",
            "   text",
            "   Claude  Opus",
            "",
            " ▎ count",
            "   s1",
            "   s2"
        ]
    );
    // A phone has no room for the choice line, but words that matter still show.
    stage.screen.resize(40, 12);
    assert_eq!(stage.text()[1..5], ["  text", "", "▎ count", "  s1"]);
    stage.parts[SESSIONS].answer(Did::And(Then::Say("Rex isn't running.".into())));
    stage.press(Code::Enter, 2_000);
    assert_eq!(stage.text()[1..4], ["  text", "  Rex isn't running.", ""]);

    // From the prompt, Esc closes the list below it.
    stage.press(Code::Up, 3_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
    stage.parts[SESSIONS].heard();
    stage.press(Code::Esc, 3_010);
    assert_eq!(stage.parts[SESSIONS].heard(), ["Esc"]);
}

fn away(words: &str, stuck: bool) -> FromDaemon {
    FromDaemon::Offline {
        words: words.into(),
        stuck,
    }
}

#[test]
fn a_daemon_that_restarts_moves_nothing_and_one_that_stays_away_is_missed() {
    let mut stage = Stage::new();
    let (before, lost) = (stage.text(), "Lost the daemon.");
    stage.screen.daemon(away("Lost it.", false), 1_000);
    stage.screen.daemon(away(lost, false), 1_050);
    assert_eq!(stage.screen.wake_at(), Some(4_000));
    stage.screen.settle(3_999);
    assert_eq!(stage.text(), before);
    // It is back.
    stage.needs(2, Vec::new(), 3_999);
    assert_eq!(stage.screen.wake_at(), None);
    // The next time it stays away. Nothing moves while the person types.
    stage.screen.daemon(away(lost, false), 5_000);
    stage.press(Code::Char('x'), 7_900);
    assert_eq!(stage.screen.wake_at(), Some(8_300));
    stage.screen.settle(8_299);
    assert_eq!(stage.text(), before);
    stage.screen.settle(8_300);
    assert_eq!(stage.screen.wake_at(), None);
    assert_eq!(stage.row(lost), stage.row("Claude  Opus") + 1);
    stage.needs(3, Vec::new(), 9_000);
    assert_eq!(stage.text(), before);
}

#[test]
fn what_only_the_person_can_mend_shows_at_once_and_in_red() {
    let mut stage = Stage::new();
    for (words, stuck, tone) in [("Run it.", true, Tone::Low), ("Wait.", false, Tone::Dim)] {
        stage.screen.daemon(away(words, stuck), 1_000);
        let rows = &stage.screen.frame().rows;
        let row = rows.iter().find(|row| row.key == "offline").unwrap();
        assert_eq!(row.spots[0].what, What::Words(Safe::new(words), tone));
    }
}

#[test]
fn each_part_gets_back_what_it_kept() {
    let stage = Stage::new();
    let saved = stage.screen.save(None);
    assert_eq!(saved.home.as_ref(), Some(&stage.screen.home));
    let parts: Vec<Shared> = (0..6).map(|_| Shared::default()).collect();
    let boxed = std::array::from_fn(|i| {
        Box::new(FakePart {
            name: NAMES[i],
            shared: parts[i].clone(),
        }) as Box<dyn Part>
    });
    let screen = Screen::new(boxed, Some(saved), None);
    assert!(screen.known);
    for (part, name) in parts.iter().zip(NAMES) {
        assert_eq!(part.heard(), [format!("restore \"{name}\"")]);
    }
}

// [screen.pointer]
#[test]
fn the_preview_follows_the_pointer_and_after_a_key_the_highlight() {
    let mut stage = Stage::wide();
    assert_eq!(
        stage.beside(),
        "",
        "there is no more to say about the prompt"
    );
    stage.point(Which::Sessions, "beta", 1_000);
    assert_eq!(stage.beside(), "beta more 0");
    // On the way to something else, over the empty rows, and over the preview.
    for (col, row) in [(4, 0), (59, 23), (70, 3)] {
        stage.screen.input(Input::Point { col, row }, 1_000);
        assert!(!stage.screen.stale, "nothing to draw for {col}, {row}");
    }
    stage.point(Which::Usage, "one", 1_000);
    assert_eq!(stage.beside(), "beta more 0", "a login has no preview here");

    // A key means the highlight, wherever the pointer rests. It counts again once it moves.
    stage.press(Code::Down, 2_000);
    assert_eq!(stage.screen.focus, Which::Sessions);
    assert_eq!(stage.beside(), "alpha more 0");
    stage.point(Which::Sessions, "beta", 2_000);
    assert_eq!(stage.beside(), "beta more 0");

    // The item is gone.
    stage.parts[SESSIONS].show(&["alpha"]);
    stage.needs(2, Vec::new(), 3_000);
    assert_eq!(stage.beside(), "alpha more 0");
}

// [screen.pointer]
#[test]
fn the_wheel_moves_the_column_that_it_is_over() {
    let mut stage = Stage::wide();
    let lists = |stage: &mut Stage| -> Vec<String> {
        let rows = stage.text().into_iter();
        rows.map(|row| row.chars().take(60).collect()).collect()
    };
    stage.point(Which::Sessions, "alpha", 1_000);
    let before = lists(&mut stage);
    stage.screen.input(Input::Wheel { by: 3, col: 60 }, 1_000);
    assert_eq!(stage.beside(), "alpha more 3");
    assert_eq!(lists(&mut stage), before);
    stage.screen.input(Input::Wheel { by: 3, col: 59 }, 1_000);
    assert_eq!(stage.beside(), "alpha more 3");
    // Another item starts at its top.
    stage.point(Which::Sessions, "beta", 1_100);
    assert_eq!(stage.beside(), "beta more 0");
}

// [screen.pointer]
#[test]
fn a_tap_on_the_preview_reaches_the_part_and_the_preview_stays() {
    let mut stage = Stage::wide();
    stage.point(Which::Sessions, "beta", 1_000);
    let mut tap = |ms| {
        stage.screen.input(Input::Tap { col: 70, row: 2 }, ms);
        (stage.parts[SESSIONS].heard().pop(), stage.beside())
    };
    let shows = || "beta more 0".to_owned();
    assert_eq!(tap(1_399), (None, shows()), "it has just come");
    assert_eq!(tap(1_799), (Some("tap more beta".into()), shows()));
    // A tap in the lists is about what the finger hit, wherever a pointer was before.
    stage.point(Which::Sessions, "alpha", 2_000);
    let item = (Region::Main, Which::Missions, "missions");
    let mut rows = stage.screen.frame().rows.iter();
    let row = rows.find(|row| row.item() == item).unwrap().y;
    stage.screen.input(Input::Tap { col: 4, row }, 3_000);
    assert_eq!(stage.beside(), "missions more 0");
}

// [screen.pointer]
#[test]
fn enter_answers_no_request_while_the_preview_shows_something_else() {
    let mut stage = Stage::wide();
    stage.needs(2, vec![need("a", "ls"), need("b", "rm")], 1_000);
    stage.press(Code::Down, 2_000);
    assert_eq!(stage.screen.focus, Which::Queue);
    let shown = |stage: &mut Stage| (stage.beside(), stage.beside_at(23));
    assert_eq!(shown(&mut stage), ("a more 0".into(), "a more 22".into()));

    // The person reads about another request, and a row at the end says what Enter does.
    stage.point(Which::Queue, "b", 3_000);
    let foot = "Enter: show Rotate the keys".to_owned();
    assert_eq!(shown(&mut stage), ("b more 0".into(), foot));
    stage.parts[QUEUE].heard();
    stage.press(Code::Enter, 4_000);
    assert_eq!(shown(&mut stage), ("a more 0".into(), "a more 22".into()));
    stage.press(Code::Enter, 4_399);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0], "a double press");
    stage.press(Code::Enter, 4_800);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);

    // The prompt takes every Enter, wherever the pointer is.
    stage.press(Code::Esc, 5_000);
    stage.parts[PROMPT].heard();
    stage.point(Which::Queue, "b", 6_000);
    assert_eq!(shown(&mut stage).1, "b more 22");
    stage.press(Code::Enter, 6_000);
    assert_eq!(stage.parts[PROMPT].heard(), ["Enter"]);
}

#[derive(Debug, Clone)]
enum Act {
    Input(Input),
    Needs(usize),
    Away(bool),
    Learned,
    Resize(u16, u16),
    Open(usize, bool),
    Show(usize, usize),
    Wait(u64),
}

fn act() -> impl Strategy<Value = Act> {
    let code = prop_oneof![
        Just(Code::Up),
        Just(Code::Down),
        Just(Code::Enter),
        Just(Code::Esc),
        Just(Code::Tab),
        Just(Code::PageDown),
        Just(Code::Char('c')),
        Just(Code::Char('f')),
    ];
    let key = (code, any::<bool>()).prop_map(|(code, ctrl)| {
        Act::Input(Input::Key(Key {
            ctrl,
            ..Key::plain(code)
        }))
    });
    prop_oneof![
        8 => key,
        3 => (0_u16..100, 0_u16..40).prop_map(|(col, row)| Act::Input(Input::Tap { col, row })),
        2 => (-4_i16..5, 0_u16..120).prop_map(|(by, col)| Act::Input(Input::Wheel { by, col })),
        2 => (0_u16..120, 0_u16..40).prop_map(|(col, row)| Act::Input(Input::Point { col, row })),
        1 => ".{0,9}".prop_map(|text| Act::Input(Input::Paste(text))),
        2 => (0_usize..4).prop_map(Act::Needs),
        1 => any::<bool>().prop_map(Act::Away),
        1 => Just(Act::Learned),
        2 => (0_u16..120, 0_u16..40).prop_map(|(c, r)| Act::Resize(c, r)),
        1 => (1_usize..6, any::<bool>()).prop_map(|(part, open)| Act::Open(part, open)),
        2 => (0_usize..6, 0_usize..5).prop_map(|(part, items)| Act::Show(part, items)),
        3 => (0_u64..600).prop_map(Act::Wait),
    ]
}

proptest! {
    #[test]
    fn nothing_that_happens_breaks_the_screen(acts in proptest::collection::vec(act(), 0..60)) {
        let mut stage = Stage::new();
        let mut ms = 1_000;
        for act in acts {
            if let Act::Wait(long) = act {
                ms += long;
            }
            stage.act(act, ms);
            let kept = stage.screen.frame().clone();
            prop_assert!(kept.rows.len() <= usize::from(stage.screen.rows));
            // At most one row has the orange mark, and it belongs to the highlighted part.
            let main = kept.main().map(|i| kept.rows[i].which);
            prop_assert!(main.is_none_or(|w| w == stage.screen.focus));
            // A frame that was kept is what a new one would be.
            stage.screen.stale = true;
            prop_assert_eq!(&kept, stage.screen.frame());
        }
    }

    // [screen.pointer]
    #[test]
    fn a_pointer_that_moves_changes_only_the_preview(
        acts in proptest::collection::vec((act(), 0_u16..120, 0_u16..24), 1..40),
    ) {
        let (mut ms, mut without, mut with) = (1_000, Stage::wide(), Stage::wide());
        for (act, col, row) in acts {
            match act {
                Act::Wait(long) => ms += long,
                // The other preview has something else there.
                Act::Input(Input::Tap { col, .. }) if col >= 60 => continue,
                // The lists have the first 60 columns only at this size.
                Act::Resize(..) => continue,
                // Only the one screen has a pointer.
                Act::Input(Input::Point { .. }) => continue,
                _ => {}
            }
            with.screen.input(Input::Point { col, row }, ms);
            with.screen.frame();
            // Enter shows the request first. Another test has that.
            let enter = matches!(&act, Act::Input(Input::Key(key)) if key.code == Code::Enter);
            if enter && with.screen.hidden_request().is_some() {
                continue;
            }
            let [without, with] = [&mut without, &mut with].map(|stage| {
                stage.act(act.clone(), ms);
                let rows = stage.screen.frame().rows.iter();
                let lists: Vec<_> = rows.filter(|r| r.region == Region::Main).cloned().collect();
                let heard: Vec<_> = stage.parts.iter().map(Shared::heard).collect();
                let screen = &mut stage.screen;
                ((heard, screen.effects(), screen.focus, screen.wake_at()), lists)
            });
            prop_assert_eq!(without.0, with.0);
            prop_assert_eq!(without.1, with.1);
        }
    }
}
