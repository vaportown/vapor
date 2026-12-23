// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The parts that ship, on the whole way from the daemon's state to a terminal, with words,
//! sizes, and keys that nobody planned for.

use super::*;
use crate::first_run::{FirstRun, Found, Here};
use crate::layout::What;
use crate::paint::{Canvas, Painter};
use crate::sample;
use crate::theme::{Colors, Rgb, Theme};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::HashSet;
use unicode_width::UnicodeWidthChar;
use vapor_proto::home::{Client, Refusal, Rex};
use vapor_vt::VtScreen;

/// What an agent could put into a title, a question, or an answer.
const WORDS: [&str; 9] = [
    "",
    "An ordinary title",
    "\x1b]52;c;aGk=\x07 copied",
    "\x1b[2J\x1b[H\u{9b}31m\x1b_Ga=d\x1b\\ gone",
    "one\r\ntwo\ttabs\0\u{7f}\x08",
    "\u{202e}txet\u{2066} \u{200f}\u{feff}",
    "👩‍🚀 é 🇧🇷 ☺\u{fe0f} \u{10eeee}\u{305}",
    "鍵を回す 鍵を回す",
    "unbroken",
];
/// The fields of the daemon's state that hold such words.
const FIELDS: [&str; 13] = [
    "brief", "by", "covers", "detail", "folder", "from", "label", "name", "plan", "status",
    "summary", "text", "title",
];

#[derive(Debug, Clone)]
struct Day {
    home: usize,
    /// Which of [`WORDS`] to use one after the other, and how many times in a row.
    words: Vec<(usize, usize)>,
    /// How many sessions, questions, missions, and logins there are.
    counts: [usize; 4],
}

impl Day {
    fn home(&self, version: u64) -> Home {
        let mut home = [sample::busy, sample::quiet, sample::first_run][self.home]();
        home.sessions.truncate(self.counts[0]);
        home.needs.truncate(self.counts[1]);
        home.missions.truncate(self.counts[2]);
        home.usage.logins.truncate(self.counts[3]);
        let mut home = serde_json::to_value(home).unwrap();
        let mut words = self.words.iter().cycle();
        reword(&mut home, &mut || {
            let (which, times) = words.next()?;
            Some(WORDS[*which].repeat(*times))
        });
        let mut home: Home = serde_json::from_value(home).unwrap();
        home.version = version;
        home
    }
}

fn reword(value: &mut Value, next: &mut impl FnMut() -> Option<String>) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                match value {
                    Value::String(text) if FIELDS.contains(&name.as_str()) => {
                        if let Some(words) = next() {
                            *text = words;
                        }
                    }
                    other => reword(other, next),
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|v| reword(v, next)),
        _ => {}
    }
}

fn day() -> impl Strategy<Value = Day> {
    let words = proptest::collection::vec((0..WORDS.len(), 1_usize..30), 0..7);
    (
        prop_oneof![6 => Just(0_usize), 1 => 1_usize..3],
        words,
        any::<[u8; 4]>(),
    )
        .prop_map(|(home, words, counts)| Day {
            home,
            words,
            counts: counts.map(|n| usize::from(n % 16)),
        })
}

/// What setup may find on a computer.
fn here() -> impl Strategy<Value = Here> {
    let rex = proptest::sample::select(vec![
        Rex::Connected,
        Rex::Connected,
        Rex::Connecting,
        Rex::NotRunning,
        Rex::NotInstalled,
        Rex::TooOld,
    ]);
    let found = || {
        proptest::sample::select(vec![
            Found::NotInstalled,
            Found::Asking,
            Found::SignedOut,
            Found::SignedIn,
        ])
    };
    let clients = (found(), found(), found());
    (rex, any::<bool>(), any::<bool>(), clients).prop_map(|(rex, service, login, found)| Here {
        rex,
        service,
        login,
        clients: vec![
            (Client::Claude, found.0),
            (Client::Codex, found.1),
            (Client::Antigravity, found.2),
        ],
    })
}

#[derive(Debug, Clone)]
enum Act {
    Key(Key),
    Tap(u16, u16),
    Wheel(i16),
    Paste(usize),
    Day(Day),
    Resize(u16, u16),
    Wait(u64),
}

fn act() -> impl Strategy<Value = Act> {
    let code = prop_oneof![
        6 => Just(Code::Down),
        3 => Just(Code::Up),
        3 => Just(Code::Enter),
        3 => Just(Code::Right),
        1 => Just(Code::Left),
        1 => Just(Code::Esc),
        2 => Just(Code::Tab),
        2 => proptest::sample::select(vec![
            Code::Backspace, Code::Delete, Code::Home, Code::End, Code::PageUp, Code::PageDown,
        ]),
        3 => proptest::sample::select(vec!['a', ' ', '/', '@', '鍵', '1']).prop_map(Code::Char),
    ];
    let ctrl =
        proptest::sample::select(vec!['a', 'c', 'e', 'f', 'g', 'k', 'n', 'p', 'u', 'w', 'y']);
    let key = prop_oneof![
        8 => (code, any::<bool>(), 0_u8..8).prop_map(|(code, shift, alt)| Key {
            shift,
            alt: alt == 0,
            ..Key::plain(code)
        }),
        1 => ctrl.prop_map(|c| Key { ctrl: true, ..Key::plain(Code::Char(c)) }),
    ];
    prop_oneof![
        12 => key.prop_map(Act::Key),
        4 => (0_u16..100, 0_u16..40).prop_map(|(col, row)| Act::Tap(col, row)),
        1 => (-9_i16..10).prop_map(Act::Wheel),
        1 => (0..WORDS.len()).prop_map(Act::Paste),
        2 => day().prop_map(Act::Day),
        2 => (0_u16..180, 0_u16..50).prop_map(|(cols, rows)| Act::Resize(cols, rows)),
        5 => (0_u64..900).prop_map(Act::Wait),
    ]
}

/// The words among the painter's own commands. Any other command stops the test.
fn only_ours(bytes: &str, pictures: bool) -> String {
    let (mut words, mut rest) = (String::new(), bytes);
    while let Some(at) = rest.find('\x1b') {
        words += &rest[..at];
        let command = &rest[at..];
        let end = if let Some(body) = command.strip_prefix("\x1b[") {
            let end = body.find(|c: char| c.is_ascii_alphabetic()).unwrap();
            let own = matches!(&body[end..=end], "H" | "K" | "m") || body.starts_with(['?', '2']);
            assert!(own, "{command:?}");
            2 + end + 1
        } else if command.starts_with("\x1b]12;#") {
            command.find('\x07').unwrap() + 1
        } else {
            assert!(pictures && command.starts_with("\x1b_G"), "{command:?}");
            command.find("\x1b\\").unwrap() + 2
        };
        rest = &command[end..];
    }
    words + rest
}

/// What the daemon might answer, one after the other.
fn answer(number: u64) -> HomeReply {
    let words = || WORDS[number as usize % WORDS.len()].repeat(9);
    match number % 4 {
        0 => HomeReply::Done,
        1 => HomeReply::Started { id: "s0".into() },
        2 => HomeReply::Found {
            sessions: sample::busy().sessions,
            chapters: sample::busy().chapters,
        },
        _ => HomeReply::Refused {
            why: Refusal::Failed,
            say: words(),
        },
    }
}

// [screen.widths]
#[test]
fn the_prompt_the_choice_and_the_answers_fit() {
    for cols in [40, 60, 80] {
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 3_600);
        screen.resize(cols, 24);
        let home = HomeEvent::All(Box::new(sample::busy()));
        screen.daemon(FromDaemon::Event(home), 0);
        let prompt = "Fix the flaky upload test";
        screen.input(Input::Paste(prompt.into()), 1_000);
        let choice = ["Claude  Opus  high", "api"];
        let answers = ["Allow once", "Reject", "Later", "Open"];
        let text = Canvas::new(screen.frame(), 24, &Theme::default())
            .grid
            .text();
        for words in [prompt].iter().chain(&choice).chain(&answers) {
            assert!(text.contains(words), "{words} at {cols}\n{text}");
        }
    }
}

/// Where a tap lands that means the place with the highlight. In a text field, a tap moves the
/// text cursor instead.
fn finger(frame: &Frame) -> Option<(u16, u16)> {
    let y = frame.target()?;
    let row = &frame.rows[y];
    let on = |what: &What| matches!(what, What::Words(_, Tone::On));
    let button = row.spots.iter().find(|s| on(&s.what));
    let spot = button.or_else(|| row.spots.iter().find(|s| s.tap.is_none()))?;
    let at = (spot.x + spot.width / 2, y as u16);
    row.cursor.is_none().then_some(at)
}

// [screen.tap]
#[test]
fn a_tap_does_what_enter_does_wherever_the_highlight_goes() {
    const ROWS: u16 = 40;
    let mut home = sample::busy();
    home.sessions.truncate(3);
    home.missions.truncate(2);
    let after = |keys: &[Code]| {
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 3_600);
        screen.resize(80, ROWS);
        let home = HomeEvent::All(Box::new(home.clone()));
        screen.daemon(FromDaemon::Event(home), 0);
        screen.frame();
        let mut ms = 1_000;
        for code in keys {
            screen.input(Input::Key(Key::plain(*code)), ms);
            screen.frame();
            ms += 1_000;
        }
        screen.effects();
        (screen, ms)
    };
    let shown = |screen: &mut Screen| {
        let frame = screen.frame();
        let text = Canvas::new(frame, ROWS, &Theme::default()).grid.text();
        (finger(frame), text)
    };
    let mut paths = VecDeque::from([vec![Code::Down]]);
    let (mut seen, mut tapped) = (HashSet::new(), HashSet::new());
    while let Some(path) = paths.pop_front() {
        let (mut by_key, ms) = after(&path);
        let before = shown(&mut by_key);
        if by_key.focus == Which::Prompt || !seen.insert(before.clone()) {
            continue;
        }
        let further = |code: Code| [&path[..], &[code]].concat();
        paths.extend([further(Code::Down), further(Code::Right)]);
        let (Some((col, row)), text) = before else {
            continue;
        };
        tapped.insert(by_key.focus);
        let (mut by_tap, _) = after(&path);
        by_key.input(Input::Key(Key::plain(Code::Enter)), ms);
        by_tap.input(Input::Tap { col, row }, ms);
        let asked = by_key.effects();
        assert_eq!(asked, by_tap.effects(), "after {path:?}\n{text}");
        let (key, tap) = (shown(&mut by_key), shown(&mut by_tap));
        assert_eq!(key, tap, "after {path:?}\n{text}");
        if asked.is_empty() {
            paths.push_back(further(Code::Enter));
        }
    }
    for which in [Which::Queue, Which::Sessions, Which::Missions] {
        assert!(tapped.contains(&which), "{which:?} was never reached");
    }
}

proptest! {
    // Each of these draws up to thirty whole screens.
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn a_terminal_shows_the_frame_and_nothing_that_someone_wrote_can_change_that(
        here in here(),
        first in day(),
        acts in proptest::collection::vec(act(), 0..30),
        pictures in any::<bool>(),
    ) {
        let theme = Theme {
            colors: Some(Colors { ink: Rgb([20; 3]), paper: Rgb([250; 3]) }),
            pictures,
            motion: pictures,
            ..Theme::default()
        };
        let mut parts = parts();
        parts[Which::Setup as usize] = Box::new(FirstRun::showing(here));
        let mut screen = Screen::new(parts, None, None);
        let mut painter = Painter::new(theme);
        let mut terminal = VtScreen::new(24, 80, 0);
        let (mut ms, mut version) = (1_000, 1);
        let mut so_far = Vec::new();
        screen.clock(sample::NOW, 3_600);
        for act in std::iter::once(Act::Day(first)).chain(acts) {
            so_far.insert(0, act.clone());
            match act {
                Act::Key(key) => screen.input(Input::Key(key), ms),
                Act::Tap(col, row) => screen.input(Input::Tap { col, row }, ms),
                Act::Wheel(by) => screen.input(Input::Wheel(by), ms),
                Act::Paste(which) => screen.input(Input::Paste(WORDS[which].into()), ms),
                Act::Day(day) => {
                    version += 1;
                    let home = HomeEvent::All(Box::new(day.home(version)));
                    screen.daemon(FromDaemon::Event(home), ms);
                }
                Act::Resize(cols, rows) => {
                    screen.resize(cols, rows);
                    terminal.resize(rows.into(), cols.into());
                }
                Act::Wait(long) => {
                    ms += long;
                    screen.settle(ms);
                }
            }
            for effect in screen.effects() {
                match effect {
                    Effect::Ask(number, _) => {
                        screen.daemon(FromDaemon::Reply(number, answer(number)), ms);
                    }
                    Effect::Edit(part, text) => screen.edited(part, Ok(text + WORDS[3])),
                    Effect::Reopen | Effect::Started | Effect::End(_) => {}
                }
            }
            let (cols, rows, wheel) = (screen.cols, screen.rows, screen.scroll.free);
            let focus = screen.focus;
            let frame = screen.frame();
            let shown = Canvas::new(frame, rows, &theme).grid.text();
            if cols >= 20 && rows >= 8 && !wheel {
                let main = frame.main().map(|i| frame.rows[i].which);
                // One line, because the check prints no more than that.
                let last = format!("{cols}x{rows}, last first: {so_far:?}");
                prop_assert_eq!(main, Some(focus), "the highlight is in view, {}\n{}", last, shown);
            }
            let bytes = painter.draw(frame, rows, ms);
            let control = only_ours(&bytes, pictures).chars().find(|c| c.is_control());
            prop_assert_eq!(control, None);
            terminal.feed(bytes.as_bytes());
            for (row, seen) in shown.lines().zip(terminal.visible_lines()) {
                // The test's terminal gives every letter one cell.
                if row.chars().all(|c| c.width() == Some(1)) {
                    prop_assert_eq!(row, seen.trim_end());
                }
            }
        }
    }
}

#[test]
fn someone_without_a_login_sees_only_the_prompt_and_the_setup() {
    let here = Here {
        rex: Rex::Connected,
        service: false,
        login: false,
        clients: vec![(Client::Claude, Found::SignedIn)],
    };
    let mut parts = parts();
    parts[Which::Setup as usize] = Box::new(FirstRun::showing(here));
    let mut screen = Screen::new(parts, None, None);
    let shown = |screen: &mut Screen| {
        let mut parts: Vec<_> = screen.frame().rows.iter().map(|row| row.which).collect();
        parts.dedup();
        parts
    };
    // First before the daemon ever ran, and then with its answer.
    assert_eq!(shown(&mut screen), [Which::Prompt, Which::Setup]);
    let home = HomeEvent::All(Box::new(sample::first_run()));
    screen.daemon(FromDaemon::Event(home), 0);
    assert_eq!(shown(&mut screen), [Which::Prompt, Which::Setup]);
}
