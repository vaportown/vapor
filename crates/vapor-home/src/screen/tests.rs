// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::fit::Token;
use crate::grid::Safe;
use crate::layout::{Row, What};
use crate::view::{Group, Head, Tap};
use proptest::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use vapor_proto::home::{HomeChange, Live, Login, LoginState, NeedKind, Now, Recent, Reply};

/// A part that shows one row or one tile per item and records each input.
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
    /// The words that an answer is about go on in the preview.
    long: bool,
    /// The preview of an item has what its session did last.
    looks: bool,
    /// Has this heading above its items.
    head: Option<Head>,
    /// Generate this many items. The stack draws what fits and the grid scrolls.
    fills: u16,
    /// What it hands over for the last row.
    foot: Foot,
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
        } else if fake.fills > 0 {
            (0..fake.fills)
                .map(|n| format!("{} {n}", self.name))
                .collect()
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
        let mut keys = self.keys(home);
        if fake.fills > 0 {
            keys.truncate(usize::from(cx.room.unwrap_or_default()));
        }
        let mut rows: Vec<Line> = keys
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
                    more: fake.long,
                    ..Line::new(
                        &*key,
                        vec![Piece::new(Tone::Text, format!("{key} asks {n}"))],
                    )
                }));
                if fake.asks > 0 {
                    let allow =
                        Piece::tap(Tone::Text, format!(" Allow {key} "), format!("allow {key}"));
                    item.push(Line {
                        tap: fake.long.then(|| Tap(key.clone())),
                        ..Line::new(&*key, vec![allow])
                    });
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

    fn compact(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let mut lines = self.lines(
            home,
            &Cx {
                room: Some(cx.rows),
                ..*cx
            },
        );
        lines.truncate(usize::from(cx.rows));
        for (n, line) in lines.iter_mut().enumerate() {
            line.marked = cx.focused && n == 0;
            line.tap = Some(Tap(usage::COMPACT.into()));
        }
        lines
    }

    fn head(&self, _home: &Home, _cx: &Cx) -> Option<Head> {
        self.shared.0.borrow().head.clone()
    }

    fn foot(&self, _home: &Home, _cx: &Cx) -> Foot {
        self.shared.0.borrow().foot.clone()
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

    fn take_back(&mut self, asked: Option<&HomeRequest>, _home: &Home, _cx: &Cx) {
        self.note(format!("take back {}", asked.is_some()));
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
        self.shared.0.borrow_mut().at = if from == From::Below { last } else { 0 };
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
        let fake = self.shared.0.borrow();
        let row = |n| {
            let words = format!("{key} more {n}");
            let tap = format!("more {key}");
            Line {
                asks: fake.long,
                ..Line::new(key, vec![Piece::tap(Tone::Text, words, tap)])
            }
        };
        (0..fake.more).map(row).collect()
    }

    fn looks_at(&self, key: &str, _home: &Home) -> Vec<String> {
        let looks = self.shared.0.borrow().looks;
        looks.then(|| key.to_owned()).into_iter().collect()
    }

    fn tiles(&self, home: &Home, _cx: &Cx) -> Tiles {
        let items = self.keys(home);
        let line = |key: &str, words: String| Line::new(key, vec![Piece::new(Tone::Dim, words)]);
        Tiles {
            field: Vec::new(),
            at: items.get(self.shared.0.borrow().at).cloned(),
            groups: vec![Group {
                name: (self.name == "sessions").then(|| line("group", "Group".into())),
                items,
                ..Group::default()
            }],
            low: false,
        }
    }

    fn tile(&self, key: &str, _home: &Home, cx: &Cx) -> Vec<Line> {
        let row = |n| Line {
            tap: Some(Tap(key.into())),
            ..Line::new("", vec![Piece::new(Tone::Text, format!("{key} row {n}"))])
        };
        (0..cx.rows).map(row).collect()
    }

    fn go_to(&mut self, key: &str, home: &Home, _cx: &Cx) {
        let at = self.keys(home).iter().position(|own| own == key);
        self.shared.0.borrow_mut().at = at.unwrap_or_default();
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

/// Where the preview begins in a pane with two columns.
const BESIDE: usize = 56;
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
        code: "wor".into(),
        plan: None,
        state: LoginState::Ready,
        windows: Vec::new(),
        speed: None,
        expiring: None,
        same_login_as: Vec::new(),
        usual_speed: None,
        sessions: 0,
        agents: None,
        read: None,
        trouble: None,
        to_claim: 0,
        claim_by: None,
        claims_itself: false,
        antigravity: None,
        sign_in_expires: None,
        uses: None,
        by_name: false,
        changed: None,
        week: None,
        day: None,
    });
    home
}

fn need(id: &str, text: &str) -> vapor_proto::home::Need {
    vapor_proto::home::Need {
        decision: None,
        id: id.into(),
        kind: NeedKind::Question,
        from: "Rotate the keys".into(),
        client: None,
        session: None,
        mission: None,
        text: text.into(),
        detail: None,
        held: None,
        care: false,
        unchecked: false,
        failed: false,
        reply: Reply::Pane,
        since: 0,
        until: None,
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

    /// The lists have the first [`BESIDE`] columns. The others show more about everything but
    /// the prompt and the logins.
    fn wide() -> Self {
        Self::sized(219, 24, &["alpha", "beta"])
    }

    /// The largest window, with four columns of tiles.
    fn full() -> Self {
        let sessions = ["s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];
        Self::sized(360, 93, &sessions)
    }

    fn sized(cols: u16, rows: u16, sessions: &[&'static str]) -> Self {
        let mut stage = Self::new();
        stage.parts[SESSIONS].show(sessions);
        for part in [QUEUE, SESSIONS, MISSIONS] {
            stage.parts[part].0.borrow_mut().more = 40;
        }
        stage.parts[QUEUE].0.borrow_mut().asks = 1;
        stage.screen.resize(cols, rows);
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
        let mut rows = self.screen.frame().rows.iter();
        let at = rows
            .find(|r| r.region != Region::Side && r.which == which && r.key == key)
            .unwrap();
        let (col, row) = (at.margins.left + 1, at.y);
        self.screen.input(Input::Point { col, row }, ms);
    }

    /// The words beside the lists in this row.
    fn beside_at(&mut self, row: usize) -> String {
        let end = self.screen.columns.side.unwrap().end() as usize;
        let row: String = self.text()[row].chars().take(end).skip(BESIDE).collect();
        row.trim_end_matches('▕').trim().to_owned()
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
    // Under the last line, the words are about what is highlighted.
    let words = |stage: &mut Stage| {
        let rows = stage.text().into_iter().map(|row| row.trim().to_owned());
        rows.take(23)
            .filter(|row| !row.is_empty() && !row.starts_with(['━', '─']))
            .collect::<Vec<_>>()
    };
    let rows = [
        "❯ text",
        "Claude  Opus",
        "Group",
        "count row 0",
        "count row 1",
        "count row 2",
        "count row 3",
        "missions row 0",
        "missions row 1",
        "missions row 2",
        "missions row 3",
        "one",
    ];
    assert_eq!(words(&mut stage), rows);
    stage.needs(2, vec![need("a", "ls")], 1_000);
    assert_eq!(
        words(&mut stage)[1..5],
        ["Claude  Opus", "a", "Group", "count row 0"]
    );
}

// [screen.rows]
#[test]
fn a_heading_stands_above_the_rows_of_its_part_or_alone() {
    let mut stage = Stage::new();
    let words = |text, short| Token::new(Tone::Text, text).or(10, short);
    let head = Head::of(Which::Missions)
        .left(vec![words("1 active", "1")])
        .right(vec![words("8 archived", "")]);
    stage.parts[MISSIONS].0.borrow_mut().head = Some(head);
    stage.screen.resize(60, 24);
    let row = stage.row("── ▾ ❖ MISSIONS · 1 active ──") as usize;
    assert!(stage.text()[row].ends_with("── 8 archived ──"));
    assert_eq!(stage.text()[row + 1].trim(), "missions row 0");
    assert_eq!(stage.text()[row + 2].trim(), "missions row 1");

    // Without a row it can still have the highlight, and Enter still reaches the part.
    stage.parts[MISSIONS].show(&[]);
    stage.screen.resize(30, 24);
    stage.press(Code::Down, 1_000);
    stage.press(Code::Down, 2_000);
    let row = stage.row("❖ MISSIONS") as usize;
    assert_eq!(stage.screen.focus, Which::Missions);
    assert_eq!(stage.text()[row], format!("{:━<30}", "━ ❖ MISSIONS · 1 "));
    stage.press(Code::Enter, 4_000);
    assert_eq!(stage.parts[MISSIONS].heard(), ["enter Above", "Enter"]);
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

// [screen.letters]
#[test]
fn a_letter_that_acted_is_taken_back_and_typed_when_a_sentence_follows() {
    let later = || HomeRequest::Later { need: "a".into() };
    let mut stage = Stage::new();
    stage.press(Code::Down, 1_000);
    stage.parts[SESSIONS].heard();
    stage.parts[SESSIONS].answer(Did::Letter(Some(Then::Ask(later()))));
    stage.press(Code::Char('x'), 2_000);
    stage.parts[SESSIONS].answer(Did::Letter(None));
    stage.press(Code::Char('x'), 2_500);
    assert_eq!(stage.screen.focus, Which::Sessions);
    stage.parts[PROMPT].heard();
    stage.press(Code::Char('y'), 3_099);
    let heard = [
        "Char('x')",
        "Char('x')",
        "take back false",
        "take back true",
        "leave",
    ];
    assert_eq!(stage.parts[SESSIONS].heard(), heard);
    let typed = ["enter Below", "Char('x')", "Char('x')", "Char('y')"];
    assert_eq!(stage.parts[PROMPT].heard(), typed);
    stage.screen.settle(9_000);
    assert!(stage.screen.effects().is_empty());

    // The prompt can have such a letter, too, while its text is empty.
    stage.parts[PROMPT].answer(Did::Letter(Some(Then::Say("Ultra".into()))));
    stage.press(Code::Char('u'), 10_000);
    assert!(stage.text().iter().any(|row| row.contains("Ultra")));
    stage.press(Code::Char('p'), 10_100);
    assert!(!stage.text().iter().any(|row| row.contains("Ultra")));
    let typed = ["Char('u')", "take back false", "Char('u')", "Char('p')"];
    assert_eq!(stage.parts[PROMPT].heard(), typed);

    // The daemon hears of it once no sentence can follow.
    stage.parts[PROMPT].answer(Did::Letter(Some(Then::Ask(later()))));
    stage.press(Code::Char('u'), 11_000);
    assert!(stage.screen.effects().is_empty());
    stage.press(Code::Char('p'), 11_600);
    assert_eq!(stage.screen.effects(), [Effect::Ask(1, later())]);
    assert_eq!(stage.parts[PROMPT].heard(), ["Char('u')", "Char('p')"]);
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
    assert_eq!(at(Code::Down), Which::Usage, "compact usage has one stop");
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
    stage.screen.input(
        Input::Wheel {
            by: 3,
            col: 0,
            row: 0,
        },
        3_000,
    );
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
    stage.screen.input(
        Input::Wheel {
            by: -3,
            col: 0,
            row: 0,
        },
        5_500,
    );
    assert!(shows(&mut stage, "b asks 0") && !shows(&mut stage, "Allow b"));
    stage.press(Code::Enter, 6_000);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0]);
    assert!(shows(&mut stage, "Allow b"));
    stage.press(Code::Enter, 6_400);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);

    // On another width the words have other rows, so the wheel's place means nothing.
    stage.screen.input(
        Input::Wheel {
            by: 9,
            col: 0,
            row: 0,
        },
        7_000,
    );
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
        assert!(text.iter().any(|row| row.contains("s1")), "{text:#?}");
    }
    stage.screen.resize(80, 24);
    let words = stage.text().into_iter().filter(|row| row.contains("said"));
    assert_eq!(words.count(), 14, "a third of the rows each");
}

#[test]
fn requests_say_which_block_asks_and_only_the_newest_search_counts() {
    let mut stage = Stage::new();
    let open = HomeRequest::Open {
        session: "s".into(),
        from: None,
        need: None,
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
            need: None,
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
    assert_eq!(stage.screen.changes_at(), 660);
    stage.parts[QUEUE].0.borrow_mut().changes = Some(600 + 20);
    stage.parts[USAGE].0.borrow_mut().changes = Some(600 + 90);
    assert_eq!(stage.screen.changes_at(), 620);
    // What was due by now is on screen, or the loop would never sleep again.
    stage.screen.clock(600 + 20, 0);
    assert_eq!(stage.screen.changes_at(), 660);
}

#[test]
fn someone_new_starts_at_the_button_and_ends_at_the_prompt() {
    let mut stage = Stage::empty();
    for part in [SESSIONS, MISSIONS, USAGE] {
        stage.parts[part].show(&["one"]);
    }
    let away = away("The daemon isn't installed.", true);
    stage.screen.daemon(away, 5);
    let words = "❯ text   The daemon isn't installed.";
    assert!(stage.text().concat().trim().starts_with(words));

    // The daemon never ran, but setup knows this computer and says what to do.
    stage.parts[SETUP].show(&["Add Claude Code"]);
    stage.screen.learned(10);
    // Between the heading and the last two rows.
    let button = "   text ▸ Add Claude Code";
    assert_eq!(stage.text()[1..22].concat(), button);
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
    assert_eq!(stage.text()[1..22].concat(), button);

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

// [screen.rows]
#[test]
fn a_list_that_loses_its_heading_gives_the_highlight_back() {
    let mut stage = Stage::new();
    stage.parts[MISSIONS].show(&[]);
    stage.parts[MISSIONS].0.borrow_mut().head = Some(Head::of(Which::Missions));
    stage.screen.stale = true;
    stage.press(Code::Down, 1_000);
    stage.press(Code::Down, 2_000);
    assert_eq!(stage.screen.focus, Which::Missions);
    let head = stage.row("❖ MISSIONS");
    let frame = stage.screen.frame();
    let target = frame.target().map(|row| &frame.rows[row]).unwrap();
    assert_eq!(
        (target.region, target.y, target.key.as_str()),
        (Region::Tiles, head, HEAD)
    );
    stage.parts[MISSIONS].0.borrow_mut().head = None;
    stage.needs(2, Vec::new(), 3_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
    let frame = stage.screen.frame();
    let target = frame.target().map(|row| frame.rows[row].which);
    assert_eq!(target, Some(Which::Prompt));
}

// [screen.rows]
#[test]
fn the_grids_share_the_rows_between_the_requests_and_usage() {
    for cols in [51, 60, 80] {
        let mut stage = Stage::new();
        stage.parts[USAGE].show(&["login"]);
        stage.screen.resize(cols, 24);
        stage.needs(2, vec![need("request", "ls")], 1_000);
        let before = stage.text();
        let session = stage.row("count row 0");
        let mission = stage.row("missions row 0");
        let usage = stage.row("login");
        assert_eq!(session, stage.row("request") + 3);
        assert!(mission > session + 3 && mission + 3 < usage);
        assert_eq!(usage, 21);

        // Two more requests take two rows from the top of the session grid.
        stage.needs(
            3,
            vec![
                need("request", "ls"),
                need("first", "ls"),
                need("last", "ls"),
            ],
            2_000,
        );
        assert_eq!(stage.row("last") + 3, session + 2);
        assert_eq!(stage.row("count row 0"), session + 2);
        let after = stage.text();
        let shifted = stage.row("missions row 0");
        assert!(shifted >= mission && shifted + 3 < usage);
        assert_eq!(after[usize::from(shifted)], before[usize::from(mission)]);
        assert_eq!(stage.row("login"), usage);

        // A new shelf may scroll. The prompt, requests and Usage stay put.
        let before = stage.text();
        stage.parts[MISSIONS].show(&["missions", "second", "third"]);
        stage.screen.stale = true;
        let after = stage.text();
        assert_eq!(
            after[..usize::from(session + 2)],
            before[..usize::from(session + 2)]
        );
        let first = stage.row("missions row 0");
        assert!(first > stage.row("count row 0") && first < usage);
        assert!(stage.row("missions row 1") < usage);
        assert_eq!(stage.row("login"), usage);

        stage.screen.resize(cols, 12);
        assert!(stage.row("request") < stage.row("login"));
        stage.screen.resize(cols, 24);
        assert_eq!(stage.text(), after);
    }
}

#[test]
fn a_long_list_has_the_screen_under_the_prompt() {
    let mut stage = Stage::new();
    stage.parts[SESSIONS].show(&["count", "s1", "s2", "s3", "s4", "s5"]);
    stage.screen.resize(80, 14);
    stage.parts[SESSIONS].answer(Did::Done);
    stage.ctrl('f', 1_000);
    stage.parts[SESSIONS].0.borrow_mut().open = true;
    assert_eq!(stage.screen.focus, Which::Sessions);
    let heading = format!("{:━<80}", "━━ ◎ SESSIONS ");
    assert_eq!(
        stage.text()[..7],
        [
            "",
            "   text",
            "   Claude  Opus",
            &heading,
            " ▸ count",
            "   s1",
            "   s2"
        ]
    );
    // A phone has no room for the choice line, but words that matter still show.
    stage.screen.resize(40, 12);
    let heading = format!("{:━<40}", "━ ◎ SESSIONS ");
    assert_eq!(stage.text()[1..5], ["  text", &heading, "▸ count", "  s1"]);
    stage.parts[SESSIONS].answer(Did::And(Then::Say("Rex isn't running.".into())));
    stage.press(Code::Enter, 2_000);
    let told = "  Rex isn't running.";
    assert_eq!(stage.text()[1..4], ["  text", told, &heading]);

    // From the prompt, Esc closes the list below it.
    stage.press(Code::Up, 3_000);
    assert_eq!(stage.screen.focus, Which::Prompt);
    stage.parts[SESSIONS].heard();
    stage.press(Code::Esc, 3_010);
    assert_eq!(stage.parts[SESSIONS].heard(), ["Esc"]);
}

#[test]
fn remote_control_refusal_stays_readable_at_narrow_and_wide_widths() {
    let message = "The session is in the group \"Missions\". To let Vapor switch groups, turn on \
                   Remote Control in Rex under Settings > General.";
    for width in [40, 60, 80] {
        let mut stage = Stage::new();
        stage.screen.resize(width, 24);
        stage.parts[SESSIONS].answer(Did::Done);
        stage.ctrl('f', 500);
        stage.screen.frame();
        stage.parts[SESSIONS].answer(Did::And(Then::Say(message.into())));
        stage.press(Code::Enter, 1_000);
        assert_eq!(stage.parts[SESSIONS].heard().last().unwrap(), "Enter");
        let rendered = stage
            .text()
            .into_iter()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            rendered.contains("Settings > General."),
            "width {width} truncated notice: {rendered}"
        );
        assert!(
            rendered.contains("Remote Control"),
            "width {width} hid Remote Control: {rendered}"
        );
    }
}

#[test]
fn an_open_list_never_hides_the_highlight() {
    let mut stage = Stage::new();
    stage.screen.resize(80, 12);
    stage.parts[SETUP].show(&["Add a login"]);
    stage.parts[SESSIONS].show(&["s1", "s2", "s3", "s4", "s5", "s6"]);
    stage.parts[SESSIONS].0.borrow_mut().open = true;
    stage.screen.stale = true;
    assert!(!stage.text().concat().contains("Add a login"));
    // The prompt leads there, such as on Tab before there is a login.
    let there = Did::And(Then::Focus(Which::Setup));
    stage.parts[PROMPT].answer(there);
    stage.press(Code::Tab, 1_000);
    assert!(stage.text().contains(&" ▸ Add a login".to_owned()));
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
    // The new connection starts with a snapshot.
    stage.event(HomeEvent::All(Box::new(home())), 3_999);
    assert_eq!(stage.screen.wake_at(), None);
    // The next time it stays away. Nothing moves while the person types.
    stage.screen.daemon(away(lost, false), 5_000);
    stage.press(Code::Char('x'), 7_900);
    assert_eq!(stage.screen.wake_at(), Some(8_300));
    stage.screen.settle(8_299);
    assert_eq!(stage.text(), before);
    stage.screen.settle(8_300);
    assert_eq!(stage.screen.wake_at(), None);
    assert!(stage.text().concat().contains(lost));
    stage.event(HomeEvent::All(Box::new(home())), 9_000);
    assert_eq!(stage.text(), before);
}

#[test]
fn words_about_the_daemon_move_nothing_that_stands_below() {
    // They need two rows, or one, or one more than what Vapor said before.
    for (cols, said) in [(40, false), (48, false), (80, false), (80, true)] {
        let mut stage = Stage::new();
        stage.screen.resize(cols, 24);
        if said {
            stage.parts[PROMPT].answer(Did::And(Then::Say("Nothing to start.".into())));
            stage.press(Code::Enter, 500);
        }
        let (before, below) = (stage.text(), usize::from(stage.row("◎ SESSIONS")));
        let words = "The daemon isn't running. Run `vapor daemon start`.";
        stage.screen.daemon(away(words, true), 1_000);
        let now = stage.text();
        assert!(now[below - 1].ends_with("start`."), "{now:#?}");
        assert_eq!(now[below..], before[below..]);
    }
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
    let mut stage = Stage::new();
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

// [screen.tap]
#[test]
fn a_light_shade_follows_the_pointer_in_every_pane() {
    let shaded = |stage: &mut Stage| -> Vec<String> {
        let rows = stage.screen.frame().rows.iter().filter(|row| row.shown);
        rows.map(|row| row.key.clone()).collect()
    };
    for cols in [40, 54, 91] {
        let mut stage = Stage::sized(cols, 40, &["s1", "s2"]);
        assert_eq!(shaded(&mut stage), [""; 0]);
        stage.point(Which::Sessions, "s2", 1_000);
        assert_eq!(shaded(&mut stage), ["s2"; 4]);
        assert_eq!(stage.screen.focus, Which::Prompt, "the highlight stays");
        // The rows move, and the pointer doesn't.
        stage.parts[SESSIONS].show(&["s0", "s1", "s2"]);
        stage.screen.stale = true;
        assert_eq!(shaded(&mut stage), ["s1"; 4]);
        // A key means the highlight, wherever the pointer rests.
        stage.press(Code::Down, 2_000);
        assert_eq!(shaded(&mut stage), [""; 0]);
        // While the person is in another window, the pointer can be anywhere.
        if cols == 40 {
            stage.screen.input(Input::Tap { col: 20, row: 39 }, 2_500);
        }
        stage.point(Which::Missions, "missions", 3_000);
        assert_eq!(shaded(&mut stage), ["missions"; 4]);
        stage.screen.input(Input::Focus(false), 4_000);
        assert_eq!(shaded(&mut stage), [""; 0]);
    }
}

// [screen.tap]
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
    for (col, row) in [(4, 0), (50, 23), (70, 3)] {
        stage.screen.input(Input::Point { col, row }, 1_000);
        assert!(!stage.screen.stale, "nothing to draw for {col}, {row}");
    }
    stage.point(Which::Usage, "one", 1_000);
    assert_eq!(stage.beside(), "beta more 0", "a login has no preview here");

    // A key means the highlight, wherever the pointer rests. It counts again once it moves.
    stage.press(Code::Right, 2_000);
    assert_eq!(stage.screen.focus, Which::Sessions);
    assert_eq!(stage.beside(), "alpha more 0");
    stage.point(Which::Sessions, "beta", 2_000);
    assert_eq!(stage.beside(), "beta more 0");

    // The item is gone.
    stage.parts[SESSIONS].show(&["alpha"]);
    stage.needs(2, Vec::new(), 3_000);
    assert_eq!(stage.beside(), "alpha more 0");
}

// [screen.tap]
#[test]
fn the_preview_comes_back_after_the_choice_of_a_model() {
    let mut stage = Stage::wide();
    stage.point(Which::Sessions, "beta", 1_000);
    assert_eq!(stage.beside(), "beta more 0");
    // The choice is open, and has more to say about each model.
    stage.parts[PROMPT].0.borrow_mut().more = 1;
    stage.press(Code::Tab, 2_000);
    assert_eq!(stage.beside(), "text more 0");
    stage.parts[PROMPT].0.borrow_mut().more = 0;
    stage.press(Code::Esc, 3_000);
    assert_eq!(stage.beside(), "beta more 0");
}

// [screen.tap]
#[test]
fn the_wheel_moves_the_column_that_it_is_over() {
    let mut stage = Stage::wide();
    let lists = |stage: &mut Stage| -> Vec<String> {
        let rows = stage.text().into_iter();
        rows.map(|row| row.chars().take(BESIDE).collect()).collect()
    };
    stage.point(Which::Sessions, "alpha", 1_000);
    let before = lists(&mut stage);
    stage.screen.input(
        Input::Wheel {
            by: 3,
            col: 56,
            row: 0,
        },
        1_000,
    );
    assert_eq!(stage.beside(), "alpha more 3");
    assert_eq!(lists(&mut stage), before);
    stage.screen.input(
        Input::Wheel {
            by: 3,
            col: 55,
            row: 0,
        },
        1_000,
    );
    assert_eq!(stage.beside(), "alpha more 3");
    // Another item starts at its top.
    stage.point(Which::Sessions, "beta", 1_100);
    assert_eq!(stage.beside(), "beta more 0");
}

// [screen.tap]
#[test]
fn a_tap_on_the_preview_reaches_the_part_and_the_preview_stays() {
    let mut stage = Stage::wide();
    stage.point(Which::Sessions, "beta", 1_000);
    let mut tap = |ms| {
        stage.screen.input(Input::Tap { col: 60, row: 2 }, ms);
        (stage.parts[SESSIONS].heard().pop(), stage.beside())
    };
    let shows = || "beta more 0".to_owned();
    assert_eq!(tap(1_399), (None, shows()), "it has just come");
    assert_eq!(tap(1_799), (Some("tap more beta".into()), shows()));
    // A tap in the lists is about what the finger hit, wherever a pointer was before.
    stage.point(Which::Sessions, "alpha", 2_000);
    let item = (Region::Tiles, Which::Missions, "missions");
    let mut rows = stage
        .screen
        .frame()
        .rows
        .iter()
        .filter(|row| row.item() == item);
    let first = rows.next().unwrap();
    let second = rows.next().unwrap();
    assert_eq!(second.y, first.y + 1);
    let (col, row) = (second.margins.left + 1, second.y);
    stage.screen.input(Input::Tap { col, row }, 3_000);
    assert_eq!(
        stage.parts[MISSIONS].heard().last().unwrap(),
        "tap missions"
    );
    assert_eq!(stage.beside(), "missions more 0");
}

// [screen.tap]
#[test]
fn enter_answers_no_request_while_the_preview_shows_something_else() {
    let mut stage = Stage::wide();
    stage.needs(2, vec![need("a", "ls"), need("b", "rm")], 1_000);
    stage.press(Code::Down, 2_000);
    assert_eq!(stage.screen.focus, Which::Queue);
    let shown = |stage: &mut Stage| (stage.beside(), stage.beside_at(20));
    assert_eq!(shown(&mut stage), ("a more 0".into(), "a more 19".into()));

    // The person reads about another request, and a row at the end says what Enter does.
    stage.point(Which::Queue, "b", 3_000);
    let foot = "Enter: show Rotate the keys".to_owned();
    assert_eq!(shown(&mut stage), ("b more 0".into(), foot));
    assert_eq!(stage.beside_at(19), "", "and it stands apart");
    stage.parts[QUEUE].heard();
    stage.press(Code::Enter, 4_000);
    assert_eq!(shown(&mut stage), ("a more 0".into(), "a more 19".into()));
    stage.press(Code::Enter, 4_399);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0], "a double press");
    stage.press(Code::Enter, 4_800);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);

    // The prompt takes every Enter, wherever the pointer is.
    stage.press(Code::Esc, 5_000);
    stage.parts[PROMPT].heard();
    stage.point(Which::Queue, "b", 6_000);
    assert_eq!(shown(&mut stage).1, "b more 19");
    stage.press(Code::Enter, 6_000);
    assert_eq!(stage.parts[PROMPT].heard(), ["Enter"]);
}

// [screen.foot]
#[test]
fn the_last_row_always_has_words() {
    let mut stage = Stage::sized(54, 24, &["s1", "s2"]);
    let last = |stage: &mut Stage| {
        let row = stage.text().pop().unwrap_or_default();
        row.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(last(&mut stage), "⇥ models · ⇧⇥ effort ↵ start");
    stage.needs(2, vec![need("a", "ls")], 1_000);
    stage.press(Code::Down, 2_000);
    assert_eq!(last(&mut stage), "a ↵ open");
    // The stack can fill in the title when the part supplies only the action.
    stage.parts[QUEUE].0.borrow_mut().foot = Foot {
        left: Vec::new(),
        right: vec![Token::new(Tone::Dim, "Enter unfold")],
    };
    stage.screen.stale = true;
    assert_eq!(last(&mut stage), "a ↵ unfold");
    stage.screen.resize(80, 24);
    assert_eq!(last(&mut stage), "a Enter unfold");

    // A tile supplies both its title and its action, even on a short row.
    stage.parts[SESSIONS].0.borrow_mut().foot = Foot {
        left: vec![Token::new(Tone::Dim, "s1")],
        right: vec![Token::new(Tone::Dim, "Enter open")],
    };
    stage.press(Code::Down, 3_000);
    assert_eq!(last(&mut stage), "s1 Enter open");
    stage.screen.resize(54, 24);
    assert_eq!(last(&mut stage), "s1 ↵ open");
    stage.press(Code::Down, 4_000);
    stage.press(Code::Down, 5_000);
    stage.press(Code::Down, 6_000);
    assert_eq!(last(&mut stage), "Usage ↵ show usage");
    stage.press(Code::Enter, 7_000);
    assert_eq!(
        stage.parts[USAGE].heard().last().unwrap(),
        "tap compact-usage"
    );
}

// [screen.rows]
#[test]
fn headings_take_three_rows_only_where_the_lists_keep_theirs() {
    for (logins, from) in [(1, 38), (8, 39), (12, 43)] {
        let mut home = home();
        home.usage.logins = vec![home.usage.logins[0].clone(); logins];
        let mut stage = Stage::new();
        stage.event(HomeEvent::All(Box::new(home)), 1_000);
        let heading = |stage: &mut Stage, rows| {
            stage.screen.resize(54, rows);
            let rows = stage.screen.frame().rows.iter();
            let rows = rows.filter(|row| row.which == Which::Sessions);
            rows.filter(|row| row.form != Form::Row).count()
        };
        for asked in [false, true] {
            if asked {
                stage.needs(2, vec![need("a", "ls")], 2_000);
            }
            let rows = [30, from - 1, from, 60].map(|rows| heading(&mut stage, rows));
            assert_eq!(rows, [1, 1, 3, 3], "{logins} logins, {asked}");
        }
    }
}

type Place = (Region, u16, u16, String);

/// Where everything stands but the queue, the preview, and the last row.
fn places<'a>(rows: impl Iterator<Item = &'a Row>) -> Vec<Place> {
    let rows = rows.filter(|row| row.which != Which::Queue && row.region != Region::Side);
    let rows = rows.filter(|row| !row.spots.is_empty() && row.form != Form::Foot);
    let place = |row: &Row| (row.region, row.margins.from, row.y, row.key.clone());
    rows.map(place).collect()
}

// [screen.rows]
#[test]
fn a_request_can_move_only_the_inline_grids_under_it() {
    for (cols, rows) in [(54, 30), (80, 24), (120, 40), (160, 50), (360, 93)] {
        let mut stage = Stage::sized(cols, rows, &["s1", "s2", "s3"]);
        let tiles = stage.screen.has_tiles();
        let stays = |stage: &mut Stage| -> Vec<Place> {
            let rows = stage.screen.frame().rows.iter();
            let rows = rows.filter(|row| tiles || row.region != Region::Tiles);
            places(rows)
        };
        let before = stays(&mut stage);
        assert!(
            before.iter().any(|p| p.3 == "text") && before.iter().any(|p| p.3 == "choice"),
            "{before:?}"
        );
        let main = before.iter().filter(|place| place.0 == Region::Main);
        let last = main.map(|place| place.2).max();
        assert_eq!(last, Some(rows - 3), "right above the line of the last row");
        stage.needs(2, vec![need("a", "ls"), need("b", "rm")], 1_000);
        assert_eq!(stays(&mut stage), before, "{cols}x{rows}");
        if !tiles {
            let sessions = &stage.screen.tiles;
            let missions = &stage.screen.missions;
            assert_eq!(missions.area.start, sessions.area.end);
            assert!(sessions.body.len() <= sessions.wall.rows);
            assert!(!missions.body.is_empty());
        }
        let text = stage.text().concat();
        assert!(text.contains("Allow b") && text.contains("s1"), "{text}");
        if !text.contains("s3") {
            // A wrapped card can push the last session below the viewport.
            // Scrolling to it leaves the requests and Usage where they were.
            let row = stage.row("s1");
            stage.screen.input(
                Input::Wheel {
                    by: 12,
                    col: 4,
                    row,
                },
                2_000,
            );
            let text = stage.text().concat();
            assert!(text.contains("Allow b") && text.contains("s3"), "{text}");
            assert_eq!(stays(&mut stage), before, "{cols}x{rows}");
        }
    }
}

/// Count visible item rows for 28 sessions, 6 missions, and 8 logins.
/// Also record where the first mission and the first usage row stand.
fn busy(cols: u16, rows: u16, asked: bool) -> ([usize; 3], [Option<u16>; 2]) {
    let mut stage = Stage::new();
    let lists = [
        (SESSIONS, Which::Sessions, 28),
        (MISSIONS, Which::Missions, 6),
        (USAGE, Which::Usage, 8),
    ];
    for (part, which, fills) in lists {
        let mut fake = stage.parts[part].0.borrow_mut();
        (fake.items, fake.fills) = (Vec::new(), fills);
        fake.head = Some(Head::of(which));
    }
    stage.parts[QUEUE].0.borrow_mut().asks = 2;
    stage.screen.resize(cols, rows);
    if asked {
        stage.needs(2, vec![need("a", "ls")], 1_000);
        assert!(stage.text().concat().contains("Allow a"), "{cols}x{rows}");
    }
    let rows = &stage.screen.frame().rows;
    let own = |which| {
        let rows = rows.iter().filter(move |row| row.which == which);
        rows.filter(|row| row.form == Form::Row && row.key != "group" && !row.spots.is_empty())
    };
    let counts = lists.map(|(_, which, _)| own(which).count());
    let first = |which| own(which).next().map(|row| row.y);
    (counts, [Which::Missions, Which::Usage].map(first))
}

// [screen.rows]
#[test]
fn busy_grids_share_the_overview_and_keep_usage_in_view() {
    for (cols, rows, usage) in [
        (36, 24, 1),
        (54, 24, 1),
        (80, 30, 3),
        (54, 40, 3),
        (104, 39, 8),
        (54, 60, 3),
        (99, 82, 8),
    ] {
        let (quiet, places) = busy(cols, rows, false);
        let (asked, then) = busy(cols, rows, true);
        for shown in [quiet, asked] {
            assert!(shown[0] >= 2 && shown[1] >= 2, "{cols}x{rows}: {shown:?}");
            assert_eq!(shown[2], usage, "{cols}x{rows}: {shown:?}");
        }
        assert_eq!(then[1], places[1], "{cols}x{rows}: Usage stays put");
        if cols >= 92 {
            assert_eq!(asked, quiet, "a request leaves both grids alone");
            assert_eq!(then, places);
        } else {
            assert!(asked[0] < quiet[0], "{cols}x{rows}: {asked:?} vs {quiet:?}");
            assert!(asked[1] <= quiet[1]);
            if quiet[1] == asked[1] {
                assert_eq!(then[0], places[0], "{cols}x{rows}: only the sessions move");
            }
        }
    }
}

// [screen.rows]
#[test]
fn what_was_tapped_stays_under_the_finger_until_the_next_key() {
    let mut stage = Stage::sized(120, 40, &["s1", "s2"]);
    let before = stage.row("one");
    // The tap opens two rows more.
    stage.parts[USAGE].show(&["one", "log out", "remove", "two"]);
    stage.tap("one", 1_000);
    assert_eq!(stage.row("one"), before);
    assert_eq!(stage.row("log out"), before + 1);
    stage.needs(2, vec![need("a", "ls")], 2_000);
    assert_eq!(
        stage.row("one"),
        before,
        "a request moves nothing here either"
    );
    stage.press(Code::Right, 3_000);
    assert_eq!(stage.row("one"), before - 2);
    assert_eq!(stage.row("two"), 37, "right above the line of the last row");
}

// [screen.rows]
#[test]
fn the_grids_move_together_to_the_right_at_92_columns() {
    for cols in [54, 75, 76, 91, 92, 120, 218, 219] {
        let mut stage = Stage::sized(cols, 50, &["s1", "s2"]);
        stage.parts[MISSIONS].show(&["m1", "m2"]);
        stage.screen.stale = true;
        let frame = stage.screen.frame();
        let item = |key| {
            let rows = frame.rows.iter().filter(|row| row.key == key);
            rows.map(|row| (row.region, row.margins.from, row.y))
                .collect::<Vec<_>>()
        };
        let [s1, s2, m1, m2] = ["s1", "s2", "m1", "m2"].map(item);
        assert_eq!(s1.len(), 4, "width {cols}");
        assert_eq!(m1.len(), 4, "width {cols}");
        assert_eq!(s1[0].0, Region::Tiles);
        assert_eq!(m1[0].0, Region::Tiles);
        assert_eq!(s1[0].1 > 0, cols >= 92, "width {cols}");
        assert_eq!(m1[0].1, s1[0].1);
        assert_eq!(m2[0].1, s2[0].1);
        assert!(m1[0].2 > s2.last().unwrap().2);
        let across = (76..92).contains(&cols) || cols >= 218;
        assert_eq!(s1[0].2 == s2[0].2, across, "width {cols}");
        assert_eq!(m1[0].2 == m2[0].2, across, "width {cols}");
        assert_eq!(s2[0].1 > s1[0].1, across, "width {cols}");
    }
}

#[test]
fn the_highlight_walks_down_the_first_column_and_then_through_the_tiles() {
    let mut stage = Stage::full();
    let mut at = |code| {
        stage.press(code, 1_000);
        stage.screen.frame();
        let (which, key) = stage.screen.highlighted().unwrap();
        assert_eq!(which, stage.screen.focus);
        key
    };
    let down: Vec<_> = (0..7).map(|_| at(Code::Down)).collect();
    assert_eq!(
        down,
        ["one", "two", "s1", "s5", "s9", "missions", "missions"]
    );
    assert_eq!(at(Code::Up), "s9", "back to the last session");
    let more = [
        Code::Up,
        Code::Right,
        Code::Up,
        Code::Right,
        Code::Down,
        Code::Down,
    ];
    assert_eq!(more.map(&mut at), ["s5", "s6", "s2", "s3", "s7", "s9"]);
    // At the left edge and at the top, it goes back to where it came from.
    assert_eq!(
        [Code::Left, Code::Right, Code::Up].map(&mut at),
        ["two", "s1", "two"]
    );
    assert_eq!(
        [Code::Up, Code::Right, Code::End].map(&mut at),
        ["one", "s1", "s9"]
    );
    assert_eq!(
        [Code::Home, Code::Left, Code::Esc].map(&mut at),
        ["s1", "one", "text"]
    );
}

// [screen.tap] [screen.guard]
#[test]
fn a_tap_below_the_closed_count_returns_to_the_end_of_the_prompt() {
    for cols in [60, 80] {
        // The menu bar fixture has no running sessions, but it has a closed count.
        let mut home = crate::sample::many(0);
        home.needs.clear();
        home.missions.clear();
        home.sessions.clear();
        let mut stage = Stage::empty();
        stage.screen = Screen::new(parts(), None, None);
        stage.screen.resize(cols, 30);
        stage.event(HomeEvent::All(Box::new(home)), 0);
        stage.screen.frame();
        let count = "12 closed in the last 7 days";
        stage.tap(count, 100);
        assert_eq!(stage.screen.focus, Which::Prompt, "the count is new");

        stage.screen.input(Input::Paste("abc".into()), 1_000);
        stage.press(Code::Home, 1_100);
        stage.press(Code::Down, 1_200);
        let row = stage.row(count);
        assert_eq!(stage.screen.focus, Which::Sessions);
        assert!(stage.text()[usize::from(row + 1)].trim().is_empty());
        stage.screen.input(
            Input::Tap {
                col: 4,
                row: row + 1,
            },
            1_250,
        );
        assert_eq!(stage.screen.focus, Which::Prompt, "{cols} columns");
        stage.press(Code::Char('Z'), 1_300);
        assert_eq!(
            stage.screen.saved_parts()["prompt"]["field"]["text"],
            "abcZ"
        );

        // Only tapping the count should request the closed sessions.
        stage.screen.frame();
        assert!(stage.screen.effects().is_empty());
        stage.screen.input(Input::Tap { col: 4, row }, 2_000);
        stage.screen.frame();
        assert_eq!(stage.screen.focus, Which::Sessions);
        assert!(
            stage
                .screen
                .effects()
                .iter()
                .any(|effect| matches!(effect, Effect::Ask(_, HomeRequest::FindClosed { .. })))
        );
    }
}

// [screen.tap]
#[test]
fn all_of_a_tile_is_one_thing_to_tap_and_to_point_at() {
    let mut stage = Stage::full();
    let tile = |stage: &mut Stage, key: &str| -> Vec<(u16, u16)> {
        let rows = stage.screen.frame().rows.iter();
        let rows = rows.filter(|row| row.region == Region::Tiles && row.key == key);
        rows.map(|row| (row.margins.left + 9, row.y)).collect()
    };
    let cells = tile(&mut stage, "s6");
    assert_eq!(cells.len(), 15);
    for (col, row) in [cells[0], cells[14]] {
        stage.point(Which::Missions, "missions", 1_000);
        stage.screen.frame();
        assert_eq!(stage.screen.side.shown.as_ref().unwrap().1, "missions");
        stage.screen.input(Input::Point { col, row }, 1_000);
        let shown = stage.screen.frame().rows.iter().filter(|row| row.shown);
        assert_eq!(shown.map(|row| &*row.key).collect::<Vec<_>>(), ["s6"; 15]);
    }
    let (col, row) = cells[14];
    stage.screen.input(Input::Tap { col, row }, 2_000);
    assert_eq!(stage.parts[SESSIONS].heard(), ["enter Above", "tap s6"]);
    // The wheel turns only what it is over.
    let before = places(stage.screen.frame().rows.iter());
    stage
        .screen
        .input(Input::Wheel { by: 3, col, row: 0 }, 3_000);
    let after = places(stage.screen.frame().rows.iter());
    assert_eq!(after, before, "all of the tiles are in view");
}

#[test]
fn nothing_moves_while_the_pointer_crosses_the_tiles() {
    let mut stage = Stage::full();
    looks(&mut stage, 1_000);
    for (col, waits) in [(4, false), (170, true), (171, true)] {
        stage.screen.input(Input::Point { col, row: 22 }, 5_000);
        stage.screen.frame();
        stage.needs(stage.version + 1, Vec::new(), 5_100);
        assert_eq!(stage.screen.stale, !waits, "{col}");
    }
    assert_eq!(stage.screen.wake_at(), Some(5_400));
    stage.screen.settle(5_400);
    assert!(stage.screen.stale);
}

#[test]
fn a_session_with_a_request_stands_for_the_request() {
    let mut stage = Stage::full();
    let asks = vapor_proto::home::Need {
        session: Some("s2".into()),
        ..need("a", "ls")
    };
    stage.needs(2, vec![asks], 1_000);
    let (col, row) = (170, 22);
    stage.screen.input(Input::Point { col, row }, 2_000);
    let cell = stage.screen.frame().at(col, row).unwrap();
    let key = stage.screen.frame().rows[cell].key.clone();
    assert_ne!(key, "s2");
    assert_eq!(stage.screen.side.shown, Some((Which::Sessions, key)));
    let rows = stage.screen.frame().rows.iter();
    let two = rows.clone().find(|row| row.key == "s2").unwrap();
    let (col, row) = (two.margins.left, two.y);
    stage.screen.input(Input::Point { col, row }, 2_000);
    // Both the request and the tile have the shade.
    let rows = stage.screen.frame().rows.iter().filter(|row| row.shown);
    let mut shown: Vec<_> = rows.map(|row| (row.region, &*row.key)).collect();
    shown.dedup();
    assert_eq!(shown, [(Region::Main, "a"), (Region::Tiles, "s2")]);
}

// [queue.show-all]
#[test]
fn an_answer_waits_for_words_that_are_only_in_the_preview() {
    let mut stage = Stage::wide();
    stage.parts[QUEUE].0.borrow_mut().long = true;
    stage.parts[QUEUE].0.borrow_mut().more = 9;
    stage.point(Which::Sessions, "beta", 1_000);
    // Updates wait for a pointer over a tile to come to rest.
    stage.needs(2, vec![need("a", "ls")], 1_400);
    assert_eq!(stage.beside(), "beta more 0");
    // The first tap brings the words there, and a second one too soon does nothing.
    stage.tap("Allow a", 2_000);
    assert_eq!(stage.parts[QUEUE].heard(), ["enter Above", "tap a"]);
    assert_eq!(stage.beside(), "a more 0");
    stage.tap("Allow a", 2_399);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0]);
    stage.tap("Allow a", 2_800);
    assert_eq!(stage.parts[QUEUE].heard(), ["tap allow a"]);

    // Enter waits for all of them, too. A preview that shows only some never lets it through.
    stage.press(Code::Enter, 3_300);
    assert_eq!(stage.parts[QUEUE].heard(), ["Enter"]);
    stage.parts[QUEUE].0.borrow_mut().more = 40;
    stage.press(Code::Char('x'), 4_000);
    stage.press(Code::Down, 4_000);
    stage.parts[QUEUE].heard();
    stage.press(Code::Enter, 9_000);
    assert_eq!(stage.parts[QUEUE].heard(), [""; 0]);
}

#[test]
fn page_keys_turn_the_preview_unless_a_part_wants_them() {
    let mut stage = Stage::wide();
    stage.point(Which::Sessions, "beta", 1_000);
    stage.press(Code::PageDown, 1_000);
    assert_eq!(
        stage.beside(),
        "beta more 18",
        "it stays with what is being read"
    );
    stage.press(Code::PageDown, 1_000);
    assert_eq!(stage.beside(), "beta more 20", "the end");
    stage.press(Code::PageUp, 1_000);
    assert_eq!(stage.beside(), "beta more 2");
}

/// What the daemon was asked to read, if it was asked.
/// The sessions whose words the daemon is asked to read by now.
fn looks(stage: &mut Stage, ms: u64) -> Option<Vec<String>> {
    in_view(stage, ms).map(|look| look.sessions)
}

fn in_view(stage: &mut Stage, ms: u64) -> Option<InView> {
    stage.screen.settle(ms);
    stage.screen.frame();
    // The loop comes around at once when something is due.
    stage.screen.settle(ms);
    let mut asked = stage
        .screen
        .effects()
        .into_iter()
        .map(|effect| match effect {
            Effect::Ask(
                _,
                HomeRequest::Look {
                    drafts,
                    sessions,
                    rows,
                    detail,
                },
            ) => InView {
                drafts,
                sessions,
                rows,
                detail,
            },
            other => panic!("{other:?}"),
        });
    let first = asked.next();
    assert_eq!(asked.next(), None);
    first
}

#[test]
fn a_full_refresh_that_hides_every_tile_sends_one_empty_look() {
    let mut stage = Stage::full();
    assert!(!looks(&mut stage, 1_000).unwrap().is_empty());
    stage.parts[SESSIONS].show(&[]);
    stage.event(HomeEvent::All(Box::new(home())), 2_000);
    assert_eq!(looks(&mut stage, 2_000), Some(Vec::new()));
    assert_eq!(looks(&mut stage, 3_000), None);
}

#[test]
fn the_daemon_reads_only_the_sessions_in_view() {
    let mut stage = Stage::full();
    let all: Vec<_> = (1..=9).map(|n| format!("s{n}")).collect();
    assert_eq!(looks(&mut stage, 1_000), Some(all.clone()));
    assert_eq!(looks(&mut stage, 2_000), None, "once");
    // Another feed knows nothing of it.
    stage.event(HomeEvent::All(Box::new(home())), 3_000);
    assert_eq!(looks(&mut stage, 3_000), Some(all.clone()));
    // Low tiles say nothing of it. The preview does, once the pointer rests.
    for part in [QUEUE, SESSIONS] {
        stage.parts[part].0.borrow_mut().looks = true;
    }
    stage.screen.resize(219, 40);
    assert_eq!(looks(&mut stage, 4_000), None);
    assert_eq!(looks(&mut stage, 4_100), Some(Vec::new()));
    for (key, ms) in [("s1", 5_000), ("s2", 5_050), ("s3", 5_100)] {
        stage.point(Which::Sessions, key, ms);
        assert_eq!(looks(&mut stage, ms), None);
    }
    assert_eq!(stage.screen.wake_at(), Some(5_200));
    assert_eq!(looks(&mut stage, 5_200), Some(vec!["s3".into()]));
    assert_eq!(stage.screen.wake_at(), None);
    // Without a preview there is nothing to read.
    stage.screen.resize(80, 24);
    looks(&mut stage, 6_000);
    assert_eq!(looks(&mut stage, 6_100), Some(Vec::new()));
}

#[test]
fn a_row_that_comes_back_into_view_shows_no_old_line() {
    let mut stage = Stage::full();
    looks(&mut stage, 1_000).unwrap();
    let live = vec![Live::Doing("Editing usage.rs".into())];
    let id = "s1".to_owned();
    stage.screen.home.live.push(Now { id, live });
    // The tiles stay in view, and then they don't.
    assert_eq!(looks(&mut stage, 2_000), None);
    assert_eq!(stage.screen.home.live("s1").len(), 1);
    stage.screen.resize(80, 24);
    looks(&mut stage, 3_000);
    assert_eq!(looks(&mut stage, 3_100), Some(Vec::new()));
    assert_eq!(stage.screen.home.live("s1"), []);
}

// [screen.fast]
#[test]
fn a_row_asks_what_goes_on_and_the_preview_asks_for_the_words_too() {
    let mut stage = Stage::sized(80, 24, &["s1", "s2", "s3", "missing"]);
    stage.screen.home.sessions = crate::sample::busy().sessions;
    let look = |sessions: &[&str], rows: &[&str]| {
        let own = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
        Some(InView {
            drafts: Vec::new(),
            detail: false,
            sessions: own(sessions),
            rows: own(rows),
        })
    };
    stage.screen.stale = true;
    assert_eq!(in_view(&mut stage, 1_000), look(&[], &["s1", "s2", "s3"]));
    let live = vec![Live::Doing("Editing usage.rs".into())];
    let id = "s1".to_owned();
    stage.screen.home.live.push(Now { id, live });
    // A session that the preview shows is asked for once, and its row keeps what it said.
    stage.parts[SESSIONS].0.borrow_mut().looks = true;
    stage.screen.resize(219, 40);
    stage.point(Which::Sessions, "s1", 2_000);
    looks(&mut stage, 2_000);
    assert_eq!(in_view(&mut stage, 2_100), look(&["s1"], &["s2", "s3"]));
    assert_eq!(stage.screen.home.live("s1").len(), 1);
}

// [screen.fast] [sessions.live]
#[test]
fn a_switch_draws_immediately_even_when_a_tool_label_is_waiting() {
    let mut stage = Stage::full();
    looks(&mut stage, 1_000);
    let say = |stage: &mut Stage, ms, item| {
        stage.version += 1;
        stage.event(
            HomeEvent::Change(Box::new(HomeChange {
                version: stage.version,
                live: vec![Now {
                    id: "s1".into(),
                    live: vec![item],
                }],
                ..HomeChange::default()
            })),
            ms,
        );
        stage.screen.wake_at()
    };
    say(&mut stage, 5_000, Live::Doing("Reading".into()));
    stage.screen.frame();
    assert_eq!(
        say(&mut stage, 5_130, Live::Doing("Editing".into())),
        Some(5_250)
    );
    say(
        &mut stage,
        5_140,
        Live::Changing(vapor_proto::home::Changing::Switching),
    );
    assert!(stage.screen.stale);
    stage.screen.frame();
    assert_eq!(stage.screen.words_due, None);
}

// [screen.fast]
#[test]
fn what_sessions_say_is_drawn_four_times_a_second_and_never_kept() {
    let mut stage = Stage::full();
    let say = |stage: &mut Stage, ms| {
        stage.version += 1;
        let mut change = HomeChange {
            version: stage.version,
            ..HomeChange::default()
        };
        // What a session did and what it is doing often travel apart.
        if stage.version.is_multiple_of(2) {
            change.recent.push(Recent {
                session: "s1".into(),
                seq: stage.version,
                moments: Vec::new(),
                more: false,
                turn: None,
            });
        } else {
            change.live.push(Now {
                id: "s1".into(),
                live: vec![Live::Beside(2)],
            });
        }
        stage.event(HomeEvent::Change(Box::new(change)), ms);
        (stage.screen.stale, stage.screen.wake_at())
    };
    looks(&mut stage, 1_000);
    assert_eq!(say(&mut stage, 5_000), (true, Some(5_000)));
    stage.screen.frame();
    assert_eq!(say(&mut stage, 5_010), (false, Some(5_250)));
    assert_eq!(say(&mut stage, 5_200), (false, Some(5_250)));
    stage.screen.settle(5_250);
    assert!(stage.screen.stale);
    stage.screen.frame();
    assert_eq!(stage.screen.wake_at(), None);
    let saved = stage.screen.save(None).home.unwrap();
    assert_eq!((saved.recent, saved.live), (Vec::new(), Vec::new()));
    let kept = &stage.screen.home;
    assert_eq!((kept.recent.len(), kept.live.len()), (1, 1));
    // The person works in another window for a while, and comes back.
    stage.screen.input(Input::Focus(false), 6_000);
    assert_eq!(say(&mut stage, 6_010), (false, Some(7_250)));
    stage.screen.input(Input::Focus(true), 6_020);
    assert!(!stage.screen.stale);
    stage.screen.settle(6_020);
    assert!(stage.screen.stale);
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

/// A column of a small pane, or of one with all three columns.
fn cell() -> impl Strategy<Value = u16> {
    prop_oneof![2 => 0_u16..120, 1 => 120_u16..400]
}

fn act() -> impl Strategy<Value = Act> {
    let code = prop_oneof![
        Just(Code::Up),
        Just(Code::Down),
        Just(Code::Left),
        Just(Code::Right),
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
        3 => (cell(), 0_u16..40).prop_map(|(col, row)| Act::Input(Input::Tap { col, row })),
        2 => (-4_i16..5, cell(), 0_u16..40).prop_map(|(by, col, row)| Act::Input(Input::Wheel { by, col, row })),
        2 => (cell(), 0_u16..40).prop_map(|(col, row)| Act::Input(Input::Point { col, row })),
        1 => ".{0,9}".prop_map(|text| Act::Input(Input::Paste(text))),
        1 => any::<bool>().prop_map(|here| Act::Input(Input::Focus(here))),
        2 => (0_usize..4).prop_map(Act::Needs),
        1 => any::<bool>().prop_map(Act::Away),
        1 => Just(Act::Learned),
        2 => (cell(), 0_u16..100).prop_map(|(c, r)| Act::Resize(c, r)),
        1 => (1_usize..6, any::<bool>()).prop_map(|(part, open)| Act::Open(part, open)),
        2 => (0_usize..6, 0_usize..5).prop_map(|(part, items)| Act::Show(part, items)),
        3 => (0_u64..600).prop_map(Act::Wait),
    ]
}

// [screen.rows]
#[test]
fn a_short_inline_grid_keeps_the_selected_tile_on_redraw() {
    for height in [12, 13] {
        for resize_first in [true, false] {
            let mut stage = Stage::new();
            stage.act(Act::Open(USAGE, true), 1_000);
            stage.screen.frame();
            if resize_first {
                stage.screen.resize(51, height);
                stage.screen.frame();
            }
            stage.press(Code::Up, 1_000);
            stage.screen.frame();
            stage.press(Code::Down, 1_000);
            stage.screen.frame();
            if !resize_first {
                stage.screen.resize(51, height);
            }
            let first = stage.screen.frame().clone();
            assert_eq!(stage.screen.focus, Which::Sessions);
            assert_eq!(
                first.main().map(|i| first.rows[i].which),
                Some(Which::Sessions)
            );
            assert_eq!(
                first.rows.iter().any(|row| row.which == Which::Usage),
                height == 13
            );
            stage.screen.stale = true;
            assert_eq!(&first, stage.screen.frame());
            stage.press(Code::Esc, 1_000);
            assert_eq!(stage.screen.focus, Which::Prompt);
            assert!(
                stage
                    .screen
                    .frame()
                    .rows
                    .iter()
                    .any(|row| row.which == Which::Usage)
            );
        }
    }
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
            // Each row has a place of its own in the pane.
            let mut places = std::collections::HashSet::new();
            for row in &kept.rows {
                prop_assert!(row.y < stage.screen.rows && row.margins.left < kept.cols.max(4));
                prop_assert!(places.insert((row.margins.from, row.y)), "{row:?}");
            }
            // At most one row has the focus mark, and it belongs to the highlighted part.
            let main = kept.main().map(|i| kept.rows[i].which);
            prop_assert!(main.is_none_or(|w| w == stage.screen.focus));
            // A frame that was kept is what a new one would be.
            stage.screen.stale = true;
            prop_assert_eq!(&kept, stage.screen.frame());
        }
    }

    // [screen.tap]
    #[test]
    fn a_pointer_that_moves_changes_only_the_preview(
        // A pointer over a tile deliberately holds incoming updates for a moment.
        acts in proptest::collection::vec((act(), 0_u16..116, 0_u16..24), 1..40),
    ) {
        let (mut ms, mut without, mut with) = (1_000, Stage::wide(), Stage::wide());
        for (act, col, row) in acts {
            match act {
                Act::Wait(long) => ms += long,
                // The other preview has something else there.
                Act::Input(Input::Tap { col, .. }) if usize::from(col) >= BESIDE => continue,
                // The lists have the first columns only at this size.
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
                let lists = rows.filter(|row| row.region == Region::Main);
                // The shade shows what the preview is about.
                let plain = |row: &Row| Row {
                    shown: false,
                    ..row.clone()
                };
                let lists: Vec<_> = lists.map(plain).collect();
                let heard: Vec<_> = stage.parts.iter().map(Shared::heard).collect();
                let screen = &mut stage.screen;
                ((heard, screen.effects(), screen.focus, screen.wake_at()), lists)
            });
            prop_assert_eq!(without.0, with.0);
            prop_assert_eq!(without.1, with.1);
        }
    }
}

// [queue.first] Use the shipping prompt, queue, and renderer with a virtual clock.
fn idle_screen(width: u16) -> (Stage, Need) {
    use vapor_proto::settings::{Row, Setting};
    let mut stage = Stage::empty();
    stage.screen = Screen::new(parts(), None, Some("vapor".into()));
    stage.screen.resize(width, 24);
    let mut h = home();
    h.settings.confirmed = true;
    h.settings.rows.push(Row {
        setting: Setting::FocusNeeds,
        on: true,
        note: None,
        fixed: None,
    });
    let mut chat = crate::sample::busy().session("s0").unwrap().clone();
    chat.id = "chat".into();
    chat.place = vapor_proto::home::Place::Rex {
        group: "work".into(),
        tab: "tab".into(),
        order: 0,
    };
    h.sessions.push(chat);
    h.needs.push(need("older", "An older item"));
    stage.event(HomeEvent::All(Box::new(h)), 0);
    stage.screen.frame();
    stage.screen.input(Input::Focus(false), 100);
    let mut n = need("fresh", "Review this edit?");
    n.session = Some("chat".into());
    n.kind = NeedKind::Permission;
    n.reply = Reply::One {
        answers: ["Allow once", "Reject"]
            .iter()
            .map(|s| vapor_proto::home::Answer {
                id: s.to_string(),
                label: s.to_string(),
                covers: None,
                opens: false,
            })
            .collect(),
    };
    (stage, n)
}

fn jump(screen: &mut Screen) -> Option<u64> {
    screen.effects().into_iter().find_map(|e| match e {
        Effect::Ask(
            number,
            HomeRequest::ShowNeed {
                need,
                seen,
                block,
                group,
            },
        ) => {
            assert_eq!(group, "work");
            assert_eq!(
                (need.as_str(), seen.as_str(), block.as_str()),
                ("fresh", "1", "vapor")
            );
            Some(number)
        }
        Effect::Ask(_, HomeRequest::Answer { .. }) => panic!("an answer went out without a choice"),
        _ => None,
    })
}

#[test]
fn idle_highlights_only_the_new_request_with_no_answer_selected() {
    for width in [36, 40, 60, 80, 140] {
        let (mut s, n) = idle_screen(width);
        let items = vec![s.screen.home.needs[0].clone(), n];
        s.needs(2, items.clone(), 1000);
        s.screen.settle(6999);
        assert_eq!(jump(&mut s.screen), None);
        s.screen.settle(7000);
        let number = jump(&mut s.screen).unwrap();
        assert_ne!(s.screen.focus, Which::Queue);
        s.screen.input(Input::Focus(true), 7001);
        s.screen.daemon(
            FromDaemon::Reply(
                number,
                HomeReply::Shown {
                    group: "home".into(),
                    say: None,
                },
            ),
            7002,
        );
        let printed = s.text().join("\n");
        assert!(printed.contains("Review this edit?"), "{printed}");
        assert_eq!(s.screen.focus, Which::Queue);
        for at in [7003, 8500] {
            s.press(Code::Enter, at);
            s.screen.frame();
            assert_eq!(jump(&mut s.screen), None);
        }
        s.needs(3, items, 9500);
        s.screen.settle(80000);
        assert_eq!(jump(&mut s.screen), None);
    }
}

#[test]
fn neither_reading_replies_nor_waiting_for_evidence_takes_focus() {
    for width in [40, 80, 160] {
        for reading in [true, false] {
            let (mut stage, mut next) = idle_screen(width);
            if reading {
                stage.press(Code::F6, 500);
                assert!(stage.screen.inbox.is_some());
            } else {
                next.kind = NeedKind::Question;
                next.decision = Some(vapor_proto::home::Decision {
                    requested: true,
                    comparison: true,
                    original: None,
                });
            }
            stage.needs(2, vec![next], 1000);
            stage.screen.settle(7000);
            assert_eq!(jump(&mut stage.screen), None);
            assert_eq!(stage.screen.inbox.is_some(), reading);
            if reading {
                assert!(stage.screen.rex_report(7000).is_some());
                assert!(stage.text().join(" ").contains("Needs you"));
            } else {
                assert!(stage.screen.rex_report(7000).is_none());
            }
        }
    }
}

#[test]
fn idle_skips_a_draft_input_stale_version_reconnect_and_the_off_switch() {
    for case in 0..9 {
        let (mut s, mut n) = idle_screen(80);
        if case == 0 {
            s.screen.input(Input::Paste("draft".into()), 500);
        }
        if case == 1 {
            s.screen.home.settings.rows.last_mut().unwrap().on = false;
        }
        s.needs(2, vec![n.clone()], 1000);
        match case {
            2 => s.press(Code::Down, 6999),
            3 => s.screen.input(Input::Point { col: 1, row: 1 }, 6999),
            4 => s.needs(3, vec![], 6999),
            5 => {
                n.seen = "2".into();
                s.needs(3, vec![n], 6999);
            }
            6 => s.event(HomeEvent::All(Box::new(s.screen.home.clone())), 6999),
            7 => s.screen.input(Input::Focus(true), 6999),
            8 => s.screen.home.sessions.clear(),
            _ => {}
        }
        s.screen.settle(7000);
        assert_eq!(jump(&mut s.screen), None, "{case}");
        if case == 0 {
            assert!(s.text().join(" ").contains("draft"));
        }
    }
}

// [screen.restart] Replay the same producer frames as the menu app.
#[test]
fn a_gap_in_the_shared_home_feed_reopens_once() {
    #[derive(serde::Deserialize)]
    struct Sample {
        format: u32,
        events: Vec<HomeEvent>,
    }
    let sample: Sample =
        serde_json::from_str(include_str!("../../../vapor-proto/fixtures/home-feed.json")).unwrap();
    assert_eq!(sample.format, vapor_proto::home::FORMAT);
    let expected: [&[&str]; 5] = [&["a", "b"], &["a", "b"], &[], &[], &["c", "d"]];
    assert_eq!(sample.events.len(), expected.len());
    let mut stage = Stage::empty();
    for (i, (event, needs)) in sample.events.into_iter().zip(expected).enumerate() {
        stage.event(event, (i + 1) as u64 * 1000);
        assert_eq!(stage.screen.home.version, [1, 2, 3, 3, 1][i]);
        assert_eq!(
            stage
                .screen
                .home
                .needs
                .iter()
                .map(|n| n.id.as_str())
                .collect::<Vec<_>>(),
            needs
        );
        assert_eq!(stage.screen.missed, i == 3);
        assert_eq!(stage.screen.effects().contains(&Effect::Reopen), i == 3);
    }
}
