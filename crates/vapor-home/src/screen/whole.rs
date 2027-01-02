// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The parts that ship, on the whole way from the daemon's state to a terminal, with words,
//! sizes, and keys that nobody planned for.

use super::*;
use crate::first_run::{FirstRun, Found, Here, Startup};
use crate::layout::{Spot, What};
use crate::motion;
use crate::paint::{Canvas, Painter};
use crate::sample;
use crate::theme::{Colors, Look, Rgb, Theme};
use crate::view::Tap;
use crate::voice::{State, Voice};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::HashSet;
use unicode_width::UnicodeWidthChar;
use vapor_proto::home::{Client, Given, Login, Place, Refusal, Rex, SessionState};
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
const FIELDS: [&str; 16] = [
    "balanced", "best", "brief", "by", "covers", "detail", "fixed", "folder", "from", "label",
    "name", "plan", "status", "summary", "text", "title",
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
        let homes = [
            sample::busy,
            sample::quiet,
            sample::first_run,
            sample::defaults,
            sample::careful,
        ];
        let mut home = homes[self.home]();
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
        prop_oneof![6 => Just(0_usize), 2 => 1_usize..5],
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
    let startup =
        proptest::sample::select(vec![Startup::Automatic, Startup::Install, Startup::Manual]);
    (rex, startup, any::<bool>(), clients).prop_map(|(rex, startup, login, found)| Here {
        rex,
        startup,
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
    ExpectInbox(bool),
    Tap(u16, u16),
    /// The button goes down here, the pointer comes here with it, and it goes up here.
    Press(u16, u16),
    Drag(u16, u16),
    Release(u16, u16),
    Point(u16, u16),
    Wheel(i16, u16, u16),
    Paste(usize),
    Day(Day),
    Resize(u16, u16),
    Wait(u64),
}

/// A cell, or a size. The largest windows take the longest to draw, so there are fewer.
fn cell() -> impl Strategy<Value = (u16, u16)> {
    prop_oneof![
        5 => (0_u16..180, 0_u16..50),
        1 => (180_u16..380, 50_u16..100),
    ]
}

fn act() -> impl Strategy<Value = Act> {
    let code = prop_oneof![
        6 => Just(Code::Down),
        3 => Just(Code::Up),
        3 => Just(Code::Enter),
        3 => Just(Code::Right),
        1 => Just(Code::Left),
        1 => Just(Code::Esc),
        1 => Just(Code::F6),
        2 => Just(Code::Tab),
        2 => proptest::sample::select(vec![
            Code::Backspace, Code::Delete, Code::Home, Code::End, Code::PageUp, Code::PageDown,
            Code::All, Code::Copy, Code::Cut, Code::Undo, Code::Erase,
        ]),
        3 => proptest::sample::select(vec!['a', ' ', '/', '@', '鍵', '1', '?']).prop_map(Code::Char),
    ];
    let ctrl = proptest::sample::select(vec![
        'a', 'c', 'e', 'f', 'g', 'k', 'l', 'n', 'p', 'u', 'w', 'x', 'y',
    ]);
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
        4 => cell().prop_map(|(col, row)| Act::Tap(col, row)),
        // Most fields are near the top.
        2 => prop_oneof![cell(), (0_u16..90, 0_u16..9)].prop_map(|(col, row)| Act::Press(col, row)),
        3 => prop_oneof![cell(), (0_u16..90, 0_u16..9)].prop_map(|(col, row)| Act::Drag(col, row)),
        1 => cell().prop_map(|(col, row)| Act::Release(col, row)),
        2 => cell().prop_map(|(col, row)| Act::Point(col, row)),
        1 => (-9_i16..10, cell()).prop_map(|(by, (col, row))| Act::Wheel(by, col, row)),
        1 => (0..WORDS.len()).prop_map(Act::Paste),
        2 => day().prop_map(Act::Day),
        2 => cell().prop_map(|(cols, rows)| Act::Resize(cols, rows)),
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
        let choice = ["Opus 5.6 · max", "/src/api"];
        let answers = ["Allow once", "Reject", "Later", "Open"];
        let text = Canvas::new(screen.frame(), 24, &Theme::default())
            .grid
            .text();
        for words in [prompt].iter().chain(&choice).chain(&answers) {
            assert!(text.contains(words), "{words} at {cols}\n{text}");
        }
    }
}

/// Where a tap lands that means what the highlight is on: the chosen button of the item, or
/// else its first words. In a text field, a tap moves the text cursor instead.
fn finger(frame: &Frame) -> Option<(u16, u16)> {
    let at = frame.target()?;
    let target = &frame.rows[at];
    let rows = frame.rows.iter().map(|row| (row.y, row));
    let item = rows.filter(|(_, row)| row.item() == target.item());
    let mut spots = item.flat_map(|(y, row)| row.spots.iter().map(move |spot| (y, spot)));
    let button = spots.find(|(_, spot)| matches!(spot.what, What::Words(_, Tone::On)));
    let words = target.spots.iter().find(|spot| spot.tap.is_none());
    let (y, spot) = button.or(words.map(|spot| (target.y, spot)))?;
    let cell = (spot.x + spot.width / 2, y);
    target.cursor.is_none().then_some(cell)
}

// [screen.tap]
#[test]
fn a_tap_does_what_enter_does_wherever_the_highlight_goes() {
    const ROWS: u16 = 40;
    let mut home = sample::busy();
    home.sessions.truncate(3);
    home.missions.truncate(2);
    let few = |login: &Login| ["codex-a", "claude-b"].contains(&login.id.as_str());
    home.usage.logins.retain(few);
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
    let tap = |screen: &mut Screen, (col, row), ms| {
        screen.input(Input::Tap { col, row }, ms);
        // The rows stay under the finger until the next key. Here they may go.
        screen.scroll.follow();
        screen.stale = true;
        (screen.effects(), shown(screen))
    };
    let mut paths = VecDeque::from([vec![Code::Down]]);
    let (mut seen, mut tapped) = (HashSet::new(), HashSet::new());
    while let Some(path) = paths.pop_front() {
        let (mut by_key, ms) = after(&path);
        let (which, before) = (by_key.focus, shown(&mut by_key));
        if which == Which::Prompt || !seen.insert(before.clone()) {
            continue;
        }
        let further = |code: Code| [&path[..], &[code]].concat();
        paths.extend([further(Code::Down), further(Code::Right)]);
        by_key.input(Input::Key(Key::plain(Code::Enter)), ms);
        let (asked, key) = (by_key.effects(), shown(&mut by_key));
        // Review setup opens a form. Compare tap and Enter at each row,
        // without enumerating the power set of its independent switches.
        if asked.is_empty() && key != before && which != Which::Setup {
            paths.push_back(further(Code::Enter));
        }
        let Some(at) = before.0.filter(|_| !asked.is_empty() || key != before) else {
            continue;
        };
        tapped.insert(which);
        let (mut by_tap, _) = after(&path);
        let (done, after) = tap(&mut by_tap, at, ms);
        if asked.is_empty() {
            let mut rows = key.1.lines().zip(after.1.lines());
            let differs = rows.find(|(key, tap)| key != tap);
            assert_eq!((&path, None, key.0), (&path, differs, after.0));
        }
        assert_eq!((&path, asked), (&path, done));
    }
    for which in [Which::Queue, Which::Sessions, Which::Missions, Which::Usage] {
        assert!(tapped.contains(&which), "{which:?} was never reached");
    }
}

#[test]
fn a_terminal_shows_the_frame_and_nothing_that_someone_wrote_can_change_that() {
    walk(16, ways());
}

// [screen.fast] [screen.rows] The first feed has live updates even for
// offscreen sessions. The scrollbar must be settled before timing a key.
#[test]
fn the_first_live_frame_already_has_the_final_scrollbar() {
    let mut screen = opened(sample::many(40), false, 220, 60);
    // As in the terminal loop, dispatch effects before painting.
    screen.prepare();
    while !screen.effects().is_empty() {
        screen.prepare();
    }
    let first = screen.frame().thumbs.clone();
    assert!(!first.is_empty());
    screen.settle(1);
    assert_eq!(screen.frame().thumbs, first);
}

// [screen.rows] A blank column has no list to scroll, even when the
// pointer is over the place where sessions will appear.
#[test]
fn a_blank_column_does_not_store_wheel_events() {
    for cols in [92, 158, 220] {
        let mut screen = opened(sample::quiet(), true, cols, 24);
        screen.frame();
        let col = screen.columns.tiles.unwrap().0.from;
        assert!(screen.tiles.area.is_empty());
        assert!(screen.missions.area.is_empty());
        let before = screen.scroll.clone();
        let sessions = screen.tiles.scroll.clone();
        let missions = screen.missions.scroll.clone();
        screen.input(Input::Wheel { by: 4, col, row: 0 }, 1000);
        screen.frame();
        assert_eq!(screen.scroll, before);
        assert_eq!(screen.tiles.scroll, sessions);
        assert_eq!(screen.missions.scroll, missions);

        let mut next = sample::many(40);
        next.version += 1;
        screen.daemon(all(next), 1500);
        screen.frame();
        assert!(!screen.tiles.body.is_empty());
        assert_eq!(screen.tiles.scroll.offset, 0);
    }
}

// [screen.rows] A wheel event over the empty session column must not
// scroll the next feed before any of its cards have been measured.
#[test]
fn a_wheel_over_empty_space_keeps_the_first_session_frame_steady() {
    let first = Day {
        home: 3,
        words: Vec::new(),
        counts: [0; 4],
    };
    let acts = vec![
        Act::Resize(92, 19),
        Act::Key(Key {
            ctrl: true,
            ..Key::plain(Code::Char('g'))
        }),
        Act::Wheel(4, 48, 0),
        Act::Wait(400),
        Act::Day(Day {
            home: 0,
            words: vec![(0, 1), (1, 3), (1, 3), (1, 4)],
            counts: [10, 4, 3, 0],
        }),
    ];
    walk(
        1,
        Just((no_clients(Startup::Automatic), first, acts, false)),
    );
}

fn no_clients(startup: Startup) -> Here {
    Here {
        rex: Rex::Connected,
        startup,
        login: false,
        clients: vec![
            (Client::Claude, Found::NotInstalled),
            (Client::Codex, Found::NotInstalled),
            (Client::Antigravity, Found::NotInstalled),
        ],
    }
}

// [screen.guard] [screen.rows] Dropping an unseen update on the first
// request used to leave the scrollbar at the old height.
#[test]
fn dropping_an_offscreen_update_keeps_the_scrollbar_in_step() {
    let here = no_clients(Startup::Manual);
    let day = Day {
        home: 0,
        words: vec![(1, 1), (1, 1), (5, 1), (0, 1), (0, 1)],
        counts: [7, 4, 6, 0],
    };
    walk(1, Just((here, day, vec![Act::Wait(0)], false)));
}

// [screen.rows] A folded group can be the only card left in a narrow
// grid before the next update fills it with sessions.
#[test]
fn the_first_draw_after_a_resize_measures_the_visible_cards() {
    let here = no_clients(Startup::Manual);
    let first = Day {
        home: 0,
        words: vec![(0, 1); 3],
        counts: [0; 4],
    };
    let next = Day {
        home: 0,
        words: vec![(2, 18), (5, 1)],
        counts: [12, 2, 4, 7],
    };
    let acts = vec![Act::Resize(69, 43), Act::Day(next)];
    walk(1, Just((here, first, acts, false)));
}

// [screen.rows] Moving the selection after scrolling must leave the
// visible cards and their scrollbar in agreement on the first draw.
#[test]
fn selecting_after_a_wheel_scroll_keeps_the_scrollbar_in_step() {
    let first = Day {
        home: 0,
        words: vec![(1, 21)],
        counts: [0; 4],
    };
    let next = Day {
        home: 0,
        words: vec![],
        counts: [7, 0, 1, 0],
    };
    let acts = vec![
        Act::Resize(110, 14),
        Act::Day(next),
        Act::Wheel(3, 56, 0),
        Act::Key(Key::plain(Code::Tab)),
        Act::Key(Key {
            shift: true,
            ..Key::plain(Code::Down)
        }),
        // Also cross the end of the list, then return to the top.
        Act::Wheel(9, 56, 0),
        Act::Wheel(9, 56, 0),
        Act::Wheel(-9, 56, 0),
        Act::Wheel(-9, 56, 0),
    ];
    walk(
        1,
        Just((no_clients(Startup::Automatic), first, acts, false)),
    );
}

// [screen.rows] [queue.changed] Expanding a scrolled reader can put
// the question back in view. Review must move with it on the first frame.
#[test]
fn a_taller_session_reader_brings_review_back_to_the_question() {
    let day = Day {
        home: 0,
        words: vec![],
        counts: [3, 2, 0, 0],
    };
    let acts = vec![
        Act::Resize(120, 3),
        Act::Wait(400),
        Act::Tap(56, 1),
        Act::Key(Key {
            alt: true,
            ..Key::plain(Code::Down)
        }),
        Act::Resize(25, 27),
    ];
    walk(1, Just((no_clients(Startup::Automatic), day, acts, false)));
}

/// Now and then the few days above miss something, and somebody else finds it.
#[test]
#[ignore = "It takes too long in a debug build. The speed test's build runs it."]
fn a_terminal_shows_the_frame_on_thousands_of_days() {
    walk(1_600, ways());
}

// [screen.rows] [screen.guard] The Replies reader owns focus until Esc, even
// when fetching the list fails and there are no replies to highlight.
#[test]
fn a_tap_opens_replies_above_the_prompt_and_esc_returns_to_it() {
    let day = Day {
        home: 0,
        words: vec![(3, 6), (1, 17), (0, 1)],
        counts: [0, 2, 2, 0],
    };
    let acts = vec![
        Act::Wait(400),
        Act::Tap(58, 16),
        Act::ExpectInbox(true),
        Act::Resize(20, 8),
        Act::Resize(8, 3),
        Act::Resize(1, 1),
        Act::Key(Key::plain(Code::Esc)),
        Act::ExpectInbox(false),
        Act::Resize(80, 24),
    ];
    walk(1, Just((no_clients(Startup::Manual), day, acts, false)));
}

/// It once kept a row about a session that the new day no longer had.
#[test]
fn a_terminal_shows_the_frame_when_a_day_without_sessions_follows() {
    let here = Here {
        clients: vec![(Client::Claude, Found::NotInstalled)],
        ..computer(false)
    };
    let day = |counts| Day {
        home: 0,
        words: Vec::new(),
        counts,
    };
    let enter = Key {
        alt: true,
        shift: true,
        ..Key::plain(Code::Enter)
    };
    let acts = vec![
        Act::Key(enter),
        Act::Wait(400),
        Act::Tap(0, 7),
        Act::Day(day([0; 4])),
        Act::Wait(400),
        Act::Wait(0),
    ];
    walk(1, Just((here, day([1, 1, 0, 0]), acts, false)));
}

// [screen.rows] [screen.widths] [sessions.live]
#[test]
fn a_landing_shows_a_gray_light_behind_its_summary_and_nowhere_else() {
    use vapor_proto::home::{Live, Now, TurnEnd};
    let theme = Theme {
        motion: true,
        colors: Some(Colors {
            ink: Rgb([237; 3]),
            paper: Rgb([10; 3]),
        }),
        ..Theme::default()
    };
    let widths = [40, 60, 80, 100, 160, 240].into_iter();
    for (cols, chosen) in widths.flat_map(|cols| [(cols, false), (cols, true)]) {
        let mut home = sample::busy();
        home.sessions.truncate(6);
        home.needs.clear();
        home.missions.clear();
        // The first one answers, the second one is done, and the others land.
        home.live = vec![Now {
            id: home.sessions[0].id.clone(),
            live: vec![Live::Output {
                at: sample::NOW,
                count: 220,
            }],
        }];
        for (i, session) in home.sessions.iter_mut().enumerate() {
            session.title = format!("Task {i}");
            session.state = match i {
                0 => SessionState::Working,
                _ => SessionState::Done,
            };
            session.turn_end = (i > 1).then_some(TurnEnd::Landing);
            session.summary = "demo/site#8 checks passed".into();
        }
        let landing = home.sessions[2].id.clone();
        let mut screen = opened(home, true, cols, 40);
        if chosen {
            screen.move_to(Which::Sessions);
            screen.stale = true;
            for i in 0.. {
                let mut rows = screen.frame().rows.iter();
                if rows.any(|row| row.marked && row.key == landing) {
                    break;
                }
                assert!(i < 12, "{cols} columns");
                screen.input(Input::Key(Key::plain(Code::Down)), 1_000 + i * 500);
            }
        }
        let mut canvas = Canvas::new(screen.frame(), 40, &theme);
        let cells = |canvas: &Canvas| -> Vec<_> {
            let runs = canvas.grid.runs().into_iter();
            runs.flat_map(|run| {
                let mut letters: Vec<_> = run.text.chars().collect();
                // Vapor's own sign takes two characters for one cell.
                if letters.len() != usize::from(run.width) {
                    letters = vec!['\u{fffd}'; run.width.into()];
                }
                // The sign of what works turns.
                let turns = |c: &char| ('\u{2800}'..='\u{28ff}').contains(c);
                letters
                    .iter_mut()
                    .filter(|c| turns(c))
                    .for_each(|c| *c = '●');
                let places = (run.x..).map(move |x| (run.y, x));
                places.zip(letters).map(move |(at, c)| (at, c, run.look))
            })
            .collect()
        };
        let first = cells(&canvas);
        let mut lit = std::collections::BTreeMap::new();
        for step in 0..64 {
            canvas.turn(step);
            for (now, before) in cells(&canvas).into_iter().zip(&first) {
                let ((at, c, look), (_, same, still)) = (now, *before);
                let paper = still.paper;
                assert_eq!((c, Look { paper, ..look }), (same, still));
                if look.paper != paper {
                    lit.insert(at, c);
                }
            }
        }
        // Sessions can stand next to each other.
        let mut words = std::collections::BTreeMap::<_, String>::new();
        let mut next = None;
        let mut start = (0, 0);
        for ((y, x), c) in lit {
            if next != Some((y, x)) {
                start = (y, x);
            }
            words.entry(start).or_default().push(c);
            next = Some((y, x + 1));
        }
        // Updates can show the same sessions again.
        let places = canvas.grid.text().matches("Landing · demo/").count();
        assert!(places >= 4, "{cols} columns: {places}");
        // The highlight stands out already.
        let lit = places - usize::from(chosen);
        for _ in 0..lit {
            let ((y, x), mut line) = words.pop_first().expect("missing landing");
            assert!(line.starts_with("Landing · demo/"), "{cols}: {line}");
            // A wrapped summary lights both rows in the same column.
            if let Some(rest) = words.remove(&(y + 1, x)) {
                line.push(' ');
                line.push_str(&rest);
                assert_eq!(line, "Landing · demo/site#8 checks passed", "{cols}");
            }
        }
        assert!(words.is_empty(), "{cols} columns: {words:?}");
    }
}

// [sessions.live] [screen.fast] [screen.widths] [screen.guard]
#[test]
fn the_selected_title_follows_live_output_across_list_and_tile_widths() {
    use vapor_proto::home::{Live, Now};
    for cols in [40, 60, 80, 92, 144, 240] {
        let mut home = sample::busy();
        home.sessions.truncate(1);
        home.sessions[0].title = "zzzzzzzzzzzzzzzzzzzzzzzzzzzz".into();
        home.needs.clear();
        home.missions.clear();
        home.live.clear();
        let mut screen = opened(home.clone(), true, cols, 40);
        let theme = Theme {
            motion: true,
            colors: Some(Colors {
                ink: Rgb([245; 3]),
                paper: Rgb([24; 3]),
            }),
            ..Theme::default()
        };
        let mut painter = Painter::new(theme);
        screen.frame();
        screen.move_to(Which::Sessions);
        screen.stale = true;
        screen.paint(&mut painter, 40, 0);
        screen.shown(0);
        let report = Now {
            id: "s0".into(),
            live: vec![Live::Output {
                at: sample::NOW + 1,
                count: 220,
            }],
        };
        screen.clock(sample::NOW + 1, 0);
        home.live = vec![report.clone()];
        home.version += 1;
        let event = HomeEvent::Change(Box::new(HomeChange {
            version: home.version,
            live: vec![report],
            ..HomeChange::default()
        }));
        screen.daemon(FromDaemon::Event(event), 500);
        screen.paint(&mut painter, 40, 500);
        screen.shown(500);
        let frame = screen.frame().clone();
        let row = frame
            .rows
            .iter()
            .find(|r| r.marked && r.key == "s0")
            .unwrap();
        let tap = (row.start + 2, row.y);
        let mut light = String::new();
        for ms in [700, 900, 1100, 1300] {
            light.push_str(&painter.step(ms));
        }
        assert!(light.contains('z'), "{cols} columns: {light:?}, {row:?}");
        assert_eq!(screen.frame(), &frame);
        screen.input(Input::Focus(false), 1350);
        screen.input(
            Input::Point {
                col: tap.0,
                row: tap.1,
            },
            1350,
        );
        assert!(screen.elsewhere());
        painter.elsewhere = screen.elsewhere();
        screen.paint(&mut painter, 40, 1350);
        assert!(!painter.step(2350).contains('z'));
        screen.input(Input::Focus(true), 2400);
        painter.elsewhere = screen.elsewhere();
        screen.paint(&mut painter, 40, 2400);
        assert!(!painter.step(2600).contains('z'));
        screen.daemon(
            FromDaemon::Offline {
                words: "Offline".into(),
                stuck: true,
            },
            2700,
        );
        screen.paint(&mut painter, 40, 2700);
        screen.daemon(all(home), 2800);
        screen.paint(&mut painter, 40, 2800);
        screen.shown(2800);
        assert!(!painter.step(3000).contains('z'));
        let after = screen
            .frame()
            .rows
            .iter()
            .find(|r| r.marked && r.key == "s0")
            .unwrap();
        assert_eq!(tap, (after.start + 2, after.y));
        assert_eq!(row.tap, after.tap);
    }
}

// [sessions.open] [screen.fast] A snapshot can arrive while a wheel gesture holds
// the list. At the two-column boundary, discard old activity between frames.
#[test]
fn a_refresh_during_a_resize_into_the_session_column_keeps_the_frame_consistent() {
    let here = Here {
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let day = Day {
        home: 0,
        words: Vec::new(),
        counts: [1, 0, 0, 0],
    };
    let acts = vec![
        Act::Wait(400),
        Act::Wheel(0, 0, 0),
        Act::Day(day.clone()),
        Act::Key(Key {
            ctrl: true,
            ..Key::plain(Code::Char('f'))
        }),
        Act::Key(Key::plain(Code::Enter)),
        Act::Resize(92, 20),
        Act::Wait(0),
    ];
    walk(1, Just((here, day, acts, false)));
}

// [screen.rows] A scroll before focusing the first answer must not move the
// highlight between two draws, even while a resize leaves no columns.
#[test]
fn redrawing_a_scrolled_question_keeps_the_same_highlight() {
    let here = Here {
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let first = Day {
        home: 0,
        words: Vec::new(),
        counts: [0; 4],
    };
    let acts = vec![
        Act::Day(Day {
            home: 0,
            words: vec![(1, 2)],
            counts: [2, 1, 0, 0],
        }),
        Act::Resize(0, 9),
        Act::Wheel(2, 0, 0),
        Act::Key(Key::plain(Code::Down)),
    ];
    walk(1, Just((here, first, acts, false)));
}

// [screen.widths] [screen.rows]
#[test]
fn setup_cannot_cover_the_selected_session_after_a_resize() {
    let here = Here {
        startup: Startup::Install,
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let day = Day {
        home: 0,
        words: Vec::new(),
        counts: [0; 4],
    };
    for mut acts in [
        vec![Act::Key(Key::plain(Code::Down)), Act::Resize(27, 12)],
        vec![Act::Resize(27, 12), Act::Key(Key::plain(Code::Down))],
    ] {
        acts.extend([
            Act::Resize(27, 24),
            Act::Resize(51, 12),
            Act::Resize(80, 24),
            Act::Key(Key::plain(Code::Down)),
        ]);
        walk(1, Just((here.clone(), day.clone(), acts, false)));
    }
}

// [screen.widths] [missions.list]
#[test]
fn resizing_a_scrolled_mission_keeps_the_chosen_action_in_view() {
    let here = Here {
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let day = Day {
        home: 0,
        words: Vec::new(),
        counts: [0, 0, 2, 0],
    };
    let acts = vec![
        Act::Wait(400),
        Act::Day(Day {
            home: 0,
            words: vec![(5, 15)],
            counts: [0, 3, 2, 0],
        }),
        Act::Tap(40, 18),
        Act::Wheel(1, 0, 0),
        Act::Resize(27, 12),
    ];
    walk(1, Just((here, day, acts, false)));
}

// [screen.rows] [missions.list]
#[test]
fn scrolling_a_full_width_mission_then_returning_to_its_actions() {
    let here = Here {
        startup: Startup::Manual,
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let day = Day {
        home: 0,
        words: vec![(4, 8), (0, 1)],
        counts: [0, 0, 1, 0],
    };
    let acts = vec![
        Act::Wait(400),
        Act::Tap(0, 18),
        Act::Key(Key {
            alt: true,
            ..Key::plain(Code::Down)
        }),
        Act::Wheel(1, 0, 0),
        Act::Key(Key::plain(Code::Down)),
    ];
    walk(1, Just((here, day, acts, false)));
}

// [screen.rows] [screen.widths] [sessions.open]
#[test]
fn restoring_a_short_window_keeps_the_focused_session_heading_visible() {
    let here = Here {
        startup: Startup::Install,
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let day = Day {
        home: 0,
        words: vec![(4, 5), (6, 12), (1, 21)],
        counts: [0, 4, 0, 0],
    };
    let acts = vec![
        Act::Resize(92, 0),
        Act::Key(Key::plain(Code::Right)),
        Act::Resize(58, 45),
    ];
    walk(1, Just((here, day, acts, false)));
}

// [screen.fast]
#[test]
fn a_highlight_that_moves_to_a_folded_session_puts_every_tile_in_place_at_once() {
    let here = Here {
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let day = |home, counts| Day {
        home,
        words: Vec::new(),
        counts,
    };
    let acts = vec![
        Act::Resize(219, 50),
        Act::Wait(400),
        Act::Day(day(0, [12, 0, 0, 0])),
        Act::Tap(116, 0),
        Act::Day(day(3, [0; 4])),
        Act::Wait(400),
    ];
    walk(1, Just((here, day(0, [0, 1, 0, 0]), acts, false)));
}

// [screen.select] [screen.fast]
#[test]
fn the_words_about_a_selection_go_with_its_text() {
    let here = Here {
        clients: [Client::Claude, Client::Codex, Client::Antigravity]
            .map(|client| (client, Found::NotInstalled))
            .into(),
        ..computer(false)
    };
    let day = |counts| Day {
        home: 0,
        words: Vec::new(),
        counts,
    };
    let (quiet, busy) = (day([0; 4]), day([0, 0, 0, 5]));
    // The end of a row that is selected gets longer.
    let counts = |counts| Day {
        words: vec![(3, 1), (1, 1), (2, 1), (1, 1), (1, 1)],
        ..day(counts)
    };
    let acts = vec![
        Act::Resize(112, 8),
        Act::Press(81, 2),
        Act::Drag(0, 0),
        Act::Point(0, 0),
        Act::Wait(400),
        Act::Day(Day {
            words: vec![(2, 1), (4, 1)],
            ..day([2, 0, 0, 0])
        }),
    ];
    walk(1, Just((here.clone(), counts([3, 4, 5, 0]), acts, false)));
    for (first, then) in [
        // Another day has other words in this place.
        (&busy, vec![Act::Day(quiet.clone()), Act::Wait(400)]),
        (
            &quiet,
            vec![Act::Day(busy.clone()), Act::Wait(262), Act::Wait(138)],
        ),
        // Another press leaves them until the button goes up.
        (
            &quiet,
            vec![Act::Wait(500), Act::Press(0, 0), Act::Release(0, 0)],
        ),
        (
            &quiet,
            vec![
                Act::Wait(500),
                Act::Press(0, 0),
                Act::Wait(500),
                Act::Point(0, 5),
            ],
        ),
    ] {
        let mut acts = vec![Act::Press(0, 0), Act::Release(0, 2)];
        acts.extend(then);
        walk(1, Just((here.clone(), first.clone(), acts, false)));
    }
    // The same for a heading, when nobody saw the button go up before.
    let drag = [Act::Press(0, 0), Act::Drag(0, 2)];
    for (first, before, then) in [
        (
            day([0, 1, 0, 0]),
            None,
            [Act::Point(0, 0), Act::Press(0, 2)],
        ),
        (
            quiet,
            Some(Act::Key(Key::plain(Code::Tab))),
            [Act::Press(3, 4), Act::Release(0, 0)],
        ),
    ] {
        let acts = before.into_iter().chain(drag.clone()).chain(then).collect();
        walk(1, Just((here.clone(), first, acts, false)));
    }
}

/// What setup finds, the first day, what happens then, and whether there are pictures.
type Way = (Here, Day, Vec<Act>, bool);

fn ways() -> impl Strategy<Value = Way> {
    let acts = proptest::collection::vec(act(), 0..30);
    (here(), day(), acts, any::<bool>())
}

/// Draws a day after everything that happens on the way, this many times.
fn walk(cases: u32, ways: impl Strategy<Value = Way>) {
    let config = ProptestConfig {
        cases,
        // Few steps say more about what went wrong than many.
        max_shrink_iters: 2_000,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    proptest!(config, |((here, first, acts, pictures) in ways)| {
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
                Act::Key(key) => {
                    let back = key == Key::plain(Code::Esc) && screen.links.is_none()
                        && screen.inbox.as_ref().is_some_and(|i| i.detail.is_none() && !i.stopped);
                    screen.input(Input::Key(key), ms);
                    if back {
                        prop_assert!(screen.inbox.is_none(), "Esc leaves Replies: {:?}", so_far);
                    }
                }
                Act::ExpectInbox(open) => prop_assert_eq!(screen.inbox.is_some(), open),
                Act::Tap(col, row) => screen.input(Input::Tap { col, row }, ms),
                Act::Press(col, row) => screen.input(Input::Press { col, row }, ms),
                Act::Drag(col, row) => screen.input(Input::Drag { col, row }, ms),
                Act::Release(col, row) => screen.input(Input::Release { col, row }, ms),
                Act::Point(col, row) => screen.input(Input::Point { col, row }, ms),
                Act::Wheel(by, col, row) => screen.input(Input::Wheel { by, col, row }, ms),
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
                    Effect::Bug | Effect::OpenLink(..) | Effect::Reopen | Effect::Started | Effect::Flash(..) | Effect::Copy(_) | Effect::End(_) => {}
                }
            }
            let (cols, rows) = (screen.cols, screen.rows);
            let focus = screen.focus;
            // A frame that was kept is what a new one would be.
            let kept = screen.frame().clone();
            // Replies takes the keys and covers the saved focus. A selected
            // exchange has its own highlight. An empty page has a way back.
            let reader = screen.inbox.as_ref().filter(|_| screen.links.is_none());
            let in_replies = reader.is_some();
            if let Some(reader) = reader {
                inbox::check_focus(reader, &kept, rows)?;
            }
            // The mission reader owns the highlight while open. Scrolling can
            // hide its action. A passive preview must never excuse a lost mark.
            let freely = if screen.mission_detail() {
                screen.side.scroll.free && kept.main().is_none()
            } else {
                screen.scroll.free || screen.tiles.scroll.free || screen.missions.scroll.free || screen.help.is_some()
            };
            screen.stale = true;
            let reads = screen.selection.reads();
            let frame = screen.frame();
            prop_assert_eq!(&kept, frame);
            let shown = Canvas::new(frame, rows, &theme).grid.text();
            // One text at a time shows a selection: the field that somebody types in, and all of
            // it at once, or a text to read, in its own column.
            let typed = frame.rows.iter().find(|row| row.cursor.is_some());
            let mut column = None;
            for row in frame.rows.iter().filter(|row| row.selected.is_some()) {
                if reads {
                    let here = (row.region, row.margins.from);
                    prop_assert_eq!(*column.get_or_insert(here), here, "{:?}", so_far);
                } else {
                    prop_assert_eq!(typed.map(Row::item), Some(row.item()), "{:?}", so_far);
                    prop_assert!(typed.is_some_and(|typed| typed.selected.is_some()), "{:?}", so_far);
                }
                prop_assert!(row.selected.iter().all(|part| part.end <= row.margins.end()));
            }
            if cols >= 20 && rows >= 8 && !freely && !in_replies {
                let main = frame.main().map(|i| frame.rows[i].which);
                prop_assert_eq!(main, Some(focus),
                    "the highlight is in view, {}x{}, last first: {:?}\n{}", cols, rows, so_far, shown);
            }
            for bytes in [painter.draw(frame, rows, ms), painter.step(ms + motion::STEP)] {
                let control = only_ours(&bytes, pictures).chars().find(|c| c.is_control());
                prop_assert_eq!(control, None);
                terminal.feed(bytes.as_bytes());
                for (row, seen) in shown.lines().zip(terminal.visible_lines()) {
                    // The test's terminal gives every letter one cell.
                    if row.chars().all(|c| c.width() == Some(1)) {
                        let still = row.chars().chain(std::iter::repeat(' '));
                        // The sign of what works moves.
                        let seen = seen.chars().zip(still).map(|(seen, still)| match seen {
                            '\u{2801}'..='\u{28ff}' if still == '●' => still,
                            _ => seen,
                        });
                        let seen: String = seen.collect();
                        prop_assert_eq!(row, seen.trim_end());
                    }
                }
            }
        }
    });
}

/// A list that is open must not hide the line that has the highlight.
#[test]
fn the_way_from_the_prompt_to_setup_ends_on_a_line_in_view() {
    let key = |code| Act::Key(Key::plain(code));
    let find = Act::Key(Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    });
    let day = |home| {
        let (words, counts) = (Vec::new(), [9; 4]);
        Act::Day(Day {
            home,
            words,
            counts,
        })
    };
    // The search is open on a day without a login, or the last login goes away behind it.
    let paths = [
        vec![day(2), find.clone(), Act::Tap(0, 1), key(Code::Enter)],
        vec![day(0), find, day(2), key(Code::Up), key(Code::Enter)],
    ];
    let here = Here {
        rex: Rex::Connected,
        startup: Startup::Automatic,
        login: false,
        clients: vec![(Client::Claude, Found::SignedOut)],
    };
    for path in paths {
        let mut parts = parts();
        parts[Which::Setup as usize] = Box::new(FirstRun::showing(here.clone()));
        let mut screen = Screen::new(parts, None, None);
        screen.clock(sample::NOW, 3_600);
        for (ms, act) in (1..).map(|n| n * 1_000).zip(&path) {
            screen.settle(ms);
            match act {
                Act::Key(key) => screen.input(Input::Key(*key), ms),
                Act::Tap(col, row) => screen.input(
                    Input::Tap {
                        col: *col,
                        row: *row,
                    },
                    ms,
                ),
                Act::Day(day) => {
                    let home = HomeEvent::All(Box::new(day.home(ms)));
                    screen.daemon(FromDaemon::Event(home), ms);
                }
                other => panic!("{other:?} isn't part of this"),
            }
            screen.frame();
        }
        let frame = screen.frame();
        let main = frame.main().map(|at| frame.rows[at].which);
        assert_eq!(main, Some(Which::Setup), "{path:?}");
    }
}

// [settings.first-run]
#[test]
fn someone_without_a_login_sees_only_the_prompt_and_the_setup() {
    let here = Here {
        rex: Rex::Connected,
        startup: Startup::Install,
        login: false,
        clients: vec![(Client::Claude, Found::SignedIn)],
    };
    let mut parts = parts();
    parts[Which::Setup as usize] = Box::new(FirstRun::showing(here));
    let mut screen = Screen::new(parts, None, None);
    let shown = |screen: &mut Screen| {
        let rows = screen.frame().rows.iter();
        let rows = rows.filter(|row| row.form == Form::Row);
        let mut parts: Vec<_> = rows.map(|row| row.which).collect();
        parts.dedup();
        parts
    };
    // First before the daemon ever ran, and then with its answer.
    assert_eq!(shown(&mut screen), [Which::Prompt, Which::Setup]);
    let home = HomeEvent::All(Box::new(sample::first_run()));
    screen.daemon(FromDaemon::Event(home), 0);
    assert_eq!(shown(&mut screen), [Which::Prompt, Which::Setup]);

    // However wide the window is, a button at the end of a row stands near its words.
    for cols in [80, 99, 156, 360] {
        screen.resize(cols, 40);
        assert_eq!(shown(&mut screen), [Which::Prompt, Which::Setup]);
        let spots = screen.frame().rows.iter().flat_map(|row| &row.spots);
        let end = spots.map(|spot| spot.x + spot.width).max();
        assert_eq!(end, Some(64), "at {cols}");
    }
}

// [settings.first-run] [screen.foot]
#[test]
fn the_first_screen_says_its_name_and_what_enter_does() {
    for (cols, rows) in [(30, 24), (36, 24), (54, 30), (80, 12), (104, 39), (156, 82)] {
        let mut screen = opened(sample::first_run(), false, cols, rows);
        let shown = text(&mut screen);
        let top: Vec<_> = shown.lines().take(3).collect();
        assert!(top.concat().contains("♨︎"), "{cols}x{rows}\n{shown}");
        assert!(top.concat().contains("VAPOR"), "{cols}x{rows}\n{shown}");
        assert!(shown.ends_with("↵ add\n"), "{cols}x{rows}\n{shown}");
        press(&mut screen, Code::Up, 1_000);
        assert_eq!(screen.focus, Which::Prompt);
        let shown = text(&mut screen);
        assert!(shown.ends_with("↵ setup\n"), "{cols}x{rows}\n{shown}");
        press(&mut screen, Code::Enter, 2_000);
        assert_eq!(screen.focus, Which::Setup);
    }
}

/// What this computer has, with or without a login.
fn computer(login: bool) -> Here {
    Here {
        rex: Rex::Connected,
        startup: Startup::Automatic,
        login,
        clients: vec![(Client::Claude, Found::SignedIn)],
    }
}

fn all(home: Home) -> FromDaemon {
    FromDaemon::Event(HomeEvent::All(Box::new(home)))
}

/// A screen of this size after the daemon's first answer.
fn opened(home: Home, login: bool, cols: u16, rows: u16) -> Screen {
    let mut parts = parts();
    parts[Which::Setup as usize] = Box::new(FirstRun::showing(computer(login)));
    let mut screen = Screen::new(parts, None, None);
    screen.clock(sample::NOW, 3_600);
    screen.resize(cols, rows);
    screen.daemon(all(home), 0);
    screen
}

fn press(screen: &mut Screen, code: Code, ms: u64) -> Vec<Effect> {
    screen.effects();
    screen.input(Input::Key(Key::plain(code)), ms);
    screen.frame();
    screen.effects()
}

fn text(screen: &mut Screen) -> String {
    let rows = screen.rows;
    Canvas::new(screen.frame(), rows, &Theme::default())
        .grid
        .text()
}

fn draft(screen: &Screen) -> Value {
    screen.saved_parts()["prompt"]["field"]["text"].clone()
}

// [prompt.choice] [screen.widths]
#[test]
fn grok_starts_with_the_effort_shown_on_the_first_screen() {
    use vapor_proto::home::{Effort, Family, Target};

    for cols in [40, 60, 80, 120] {
        let mut screen = opened(sample::grok(), true, cols, 32);
        screen.input(Input::Paste("Check the build".into()), 1_000);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Grok 5 Beta · high")
                && !shown.contains("Grok · Grok")
                && !shown.contains("Grok 5 Beta 5"),
            "{shown}"
        );
        let effects = press(&mut screen, Code::Enter, 2_000);
        assert!(effects.iter().any(|e| matches!(e,
            Effect::Ask(_, HomeRequest::Start { choice, .. })
                if choice.target == Target::Model(Family::Grok) && choice.effort == Some(Effort::High)
        )), "{shown}");
    }
}

// [prompt.choice] [screen.widths] [screen.guard]
#[test]
fn a_fresh_screen_can_start_without_adding_a_login_and_follows_a_moved_choice() {
    for cols in [40, 60, 80, 120] {
        let mut home = sample::connections();
        let expected = home.choices.connections[0].token();
        let mut screen = opened(home.clone(), false, cols, 26);
        let first = text(&mut screen);
        assert!(
            first.contains("Choose a connection") && !first.contains("add a login"),
            "{first}"
        );
        screen.input(Input::Paste("Check the build".into()), 1_000);
        press(&mut screen, Code::Tab, 1_500);
        press(&mut screen, Code::Down, 2_000);
        let chosen = text(&mut screen);
        assert!(
            chosen.contains("payments")
                && chosen.contains("code-eu")
                && chosen.contains("Payments"),
            "{chosen}"
        );
        home.choices.connections.reverse();
        home.version += 1;
        screen.daemon(all(home), 2_600);
        screen.frame();
        assert!(
            press(&mut screen, Code::Enter, 2_650)
                .iter()
                .all(|e| !matches!(e, Effect::Ask(_, HomeRequest::Start { .. })))
        );
        let chosen = press(&mut screen, Code::Enter, 3_100);
        assert!(chosen.iter().all(|e| !matches!(e, Effect::Ask(..))));
        assert_eq!(draft(&screen), "Check the build");
        let effects = press(&mut screen, Code::Enter, 3_600);
        assert!(
            effects.iter().any(
                |e| matches!(e, Effect::Ask(_, HomeRequest::Start{choice,..})
            if choice.login.as_ref()==Some(&expected))
            ),
            "{}",
            text(&mut screen)
        );
    }
}

/// The rows with words in them. How many requests wait stands at the bottom of every screen that
/// has no place for them.
fn filled(frame: &Frame) -> impl Iterator<Item = &Row> {
    let rows = frame.rows.iter();
    rows.filter(|row| !row.spots.is_empty() && row.key != HIDDEN_COUNT)
}

/// The parts that show something, and the words that have the highlight.
fn view(screen: &mut Screen) -> (HashSet<Which>, String) {
    let frame = screen.frame();
    let parts = filled(frame).map(|row| row.which).collect();
    let words = frame.main().and_then(|at| {
        let mut spots = frame.rows[at].spots.iter();
        spots.find_map(|spot| match &spot.what {
            What::Words(words, _) => Some(words.as_str().trim().to_owned()),
            _ => None,
        })
    });
    (parts, words.unwrap_or_default())
}

/// The number of the request that keeps the list.
fn keeps(effects: &[Effect]) -> u64 {
    match effects {
        [Effect::Ask(number, HomeRequest::Set { confirm: true, .. })] => *number,
        other => panic!("{other:?}"),
    }
}

// [settings.first-run]
#[test]
fn the_list_has_the_screen_until_somebody_keeps_it() {
    // Somebody new, and somebody who updates in the middle of their work.
    let mut busy = sample::busy();
    busy.settings.confirmed = false;
    let only = HashSet::from([Which::Prompt, Which::Setup]);
    for home in [sample::defaults(), busy] {
        for cols in [40, 60, 80, 156, 360] {
            let mut screen = opened(home.clone(), true, cols, 60);
            assert_eq!(view(&mut screen), (only.clone(), "Keep these".into()));
            // However wide the window is, its rows are no longer than a book's.
            let spots = filled(screen.frame()).flat_map(|row| &row.spots);
            let end = spots.map(|spot| spot.x + spot.width).max().unwrap();
            assert!(end <= 104, "{end} at {cols}");

            let number = keeps(&press(&mut screen, Code::Enter, 1_000));
            assert!(text(&mut screen).contains("Saving…"));
            screen.daemon(FromDaemon::Reply(number, HomeReply::Done), 1_010);
            // The rest of the screen is there before the daemon's next state, and after it.
            for ms in [1_020, 2_000] {
                let (parts, _) = view(&mut screen);
                assert_eq!(screen.focus, Which::Prompt);
                let visible = if cols == 40 && !home.sessions.is_empty() {
                    Which::Sessions
                } else {
                    Which::Usage
                };
                assert!(!parts.contains(&Which::Setup) && parts.contains(&visible));
                let mut kept = home.clone();
                kept.version += ms;
                kept.settings.confirmed = true;
                screen.daemon(all(kept), ms);
                screen.settle(ms + 500);
            }
        }
    }
}

// [settings.first-run]
#[test]
fn a_terminal_of_24_rows_shows_the_whole_list() {
    for cols in [54, 80, 156] {
        let mut screen = opened(sample::defaults(), true, cols, 24);
        let shown = text(&mut screen);
        for words in [
            "vapor shepherd reclaim --dry-run",
            "Default effort",
            "Scale missions",
            "Use spare weekly quota",
            "local Ollama",
            "GitHub PRs every 2h.",
            "Removes merged worktrees after 7 days.",
            "Money,",
            "including Grok",
            "Max $0.20/day.",
            "Keep these",
        ] {
            assert!(shown.contains(words), "{words} at {cols}\n{shown}");
        }
        keeps(&press(&mut screen, Code::Enter, 1_000));
    }
}

// [settings.first-run]
#[test]
fn the_shade_in_the_list_is_behind_one_item() {
    let mut screen = opened(sample::defaults(), true, 80, 30);
    let shaded = |screen: &mut Screen| {
        let lit = screen.frame().lit().into_iter();
        lit.filter(|lit| *lit).count()
    };
    // The button, the two rows about summaries, and the one about switching.
    assert_eq!(shaded(&mut screen), 1);
    for (ms, rows) in [(1_000, 2), (2_000, 1)] {
        press(&mut screen, Code::Up, ms);
        assert_eq!(shaded(&mut screen), rows);
    }
}

// [settings.now]
#[test]
fn the_last_row_is_about_a_dim_switch_and_not_its_mark() {
    for (cols, key) in [(40, "↵ off"), (54, "↵ off"), (80, "Enter turn off")] {
        let mut screen = opened(sample::careful(), true, cols, 90);
        screen.frame();
        if cols == 40 {
            screen.input(Input::Tap { col: 34, row: 89 }, 500);
        }
        let shown = text(&mut screen);
        let pills = shown.lines().enumerate().filter_map(|(row, words)| {
            let before = words.split_once("Settings")?.0;
            Some((before.chars().count(), row))
        });
        let (col, row) = pills.last().unwrap();
        let (col, row) = (col as u16, row as u16);
        screen.input(Input::Tap { col, row }, 1_000);
        let mut last = |downs: u64, ms| {
            for down in 0..downs {
                press(&mut screen, Code::Down, ms + down);
            }
            let shown = text(&mut screen);
            let last = if cols == 40 { 87 } else { 89 };
            let row = shown.lines().nth(last).unwrap().split_whitespace();
            row.collect::<Vec<_>>().join(" ")
        };
        // The service holds this one, and the other waits for the switch above it.
        assert_eq!(last(2, 2_000), "You can't change this here.");
        assert_eq!(
            last(4, 3_000),
            format!("Also switch to another client {key}")
        );
    }
}

// [settings.first-run] [screen.guard] [screen.foot]
#[test]
fn a_small_pane_shows_the_list_from_the_top_and_the_first_enter_shows_the_button() {
    for (cols, rows) in [(30, 20), (40, 24), (60, 20), (80, 16)] {
        let mut screen = opened(sample::defaults(), true, cols, rows);
        // Also when the pane gets its width a moment later.
        for cols in [cols, cols + 7, cols] {
            screen.resize(cols, rows);
            let first = text(&mut screen);
            assert!(first.contains("Default effort") && !first.contains("Keep these"));
            let foot = first.lines().last().unwrap();
            assert!(foot.contains("review") && !foot.contains("keep"), "{first}");
        }
        assert_eq!(press(&mut screen, Code::Enter, 1_000), []);
        let then = text(&mut screen);
        assert!(then.contains("Keep these") && then.contains("Summarize sessions"));
        assert!(then.lines().last().unwrap().contains("keep"), "{then}");
        keeps(&press(&mut screen, Code::Enter, 2_000));
    }
}

// [settings.first-run]
#[test]
fn the_list_opens_with_the_first_login_whoever_sees_it_first() {
    for computer_first in [false, true] {
        let mut screen = opened(sample::first_run(), false, 80, 30);
        assert_eq!(view(&mut screen).1, "Add Claude Code");
        press(&mut screen, Code::Enter, 1_000);
        if computer_first {
            let part = FirstRun::showing(computer(true));
            screen.parts[Which::Setup as usize] = Box::new(part);
            screen.learned(1_500);
            assert_eq!(view(&mut screen).0, HashSet::from([Which::Prompt]));
        }
        let mut home = sample::defaults();
        home.version += 1;
        screen.daemon(all(home), 2_000);
        assert_eq!(view(&mut screen).1, "Keep these");
        // An Enter that was meant for the login doesn't count.
        assert_eq!(press(&mut screen, Code::Enter, 2_100), []);
        keeps(&press(&mut screen, Code::Enter, 3_000));
    }
}

// [settings.first-run]
#[test]
fn somebody_who_types_finds_the_list_as_one_row() {
    for (cols, rows) in [(40, 50), (40, 60), (80, 30), (156, 50)] {
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 3_600);
        screen.resize(cols, rows);
        // The daemon answers while somebody already types.
        screen.input(Input::Paste("Fix the".into()), 1_000);
        screen.daemon(all(sample::defaults()), 1_100);
        screen.settle(2_000);
        assert_eq!(screen.focus, Which::Prompt);
        let (parts, _) = view(&mut screen);
        assert!(parts.contains(&Which::Usage));
        let shown = text(&mut screen);
        assert!(shown.contains("Review Vapor defaults…") && !shown.contains("Keep these"));

        // It opens when they ask for it, and Esc or a letter goes on without it.
        for (ms, back) in [(3_000, Code::Esc), (6_000, Code::Char('x'))] {
            let further = (0..50).take_while(|_| {
                assert_eq!(press(&mut screen, Code::Down, ms), []);
                screen.focus != Which::Setup
            });
            assert!(further.count() < 50, "the row is out of reach");
            assert_eq!(press(&mut screen, Code::Enter, ms + 1_000), []);
            if (cols, rows) == (40, 50) {
                // The new choice puts the button below the fold here.
                // The first Enter brings its terms into view without saving.
                let top = text(&mut screen);
                assert!(top.contains("Default effort") && !top.contains("Keep these"));
                assert!(top.lines().last().unwrap().contains("review"));
                assert_eq!(press(&mut screen, Code::Enter, ms + 1_050), []);
            }
            assert_eq!(
                view(&mut screen).1,
                "Keep these",
                "{cols}\n{}",
                text(&mut screen)
            );
            // Space is for the switches here, also with a draft.
            press(&mut screen, Code::Up, ms + 1_100);
            press(&mut screen, Code::Char(' '), ms + 1_200);
            assert!(text(&mut screen).contains("[ ] Summarize sessions"));
            press(&mut screen, Code::Char(' '), ms + 1_700);
            assert_eq!(draft(&screen), "Fix the");
            press(&mut screen, back, ms + 2_000);
            assert_eq!(screen.focus, Which::Prompt);
            assert!(text(&mut screen).contains("Review Vapor defaults…"));
        }
        assert_eq!(draft(&screen), "Fix thex");
    }
}

// [settings.first-run]
#[test]
fn a_daemon_that_does_not_answer_leaves_the_list_as_it_is() {
    let mut screen = opened(sample::defaults(), true, 80, 30);
    press(&mut screen, Code::Up, 1_000);
    press(&mut screen, Code::Enter, 2_000);
    press(&mut screen, Code::Down, 2_500);
    let keep = press(&mut screen, Code::Enter, 3_000);
    let number = keeps(&keep);
    // What the link says for a daemon that is away, or that takes too long.
    let say = "The daemon didn't answer.";
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: say.into(),
    };
    screen.daemon(FromDaemon::Reply(number, refused), 33_000);
    let shown = text(&mut screen);
    for words in [say, "[ ] Summarize sessions", "Keep these"] {
        assert!(shown.contains(words), "{words}\n{shown}");
    }
    assert_eq!(view(&mut screen).1, "Keep these");
    let again = press(&mut screen, Code::Enter, 34_000);
    assert!(keeps(&again) != number);
    let asked = |effects: Vec<Effect>| match effects.into_iter().next() {
        Some(Effect::Ask(_, request)) => request,
        other => panic!("{other:?}"),
    };
    assert_eq!(asked(again), asked(keep));
}

#[test]
fn a_command_that_waits_for_the_person_is_never_kept() {
    let mut home = sample::busy();
    let need = home
        .needs
        .iter_mut()
        .find(|n| n.kind == NeedKind::Permission);
    let need = need.unwrap();
    need.text = "Run curl -u me:hunter2 example.com".into();
    need.detail = Some("It needs hunter2.".into());
    need.held = Some("It sends hunter2 to another host.".into());
    // Some clients name the command when they report that they wait.
    let mut sessions = home.sessions.iter_mut();
    let asks = sessions.find(|s| need.session.as_ref() == Some(&s.id));
    asks.unwrap().summary = "Allow Bash: curl -u me:hunter2 example.com".into();
    let (id, sent) = (need.id.clone(), home.clone());
    let mut screen = Screen::new(parts(), None, None);
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
    let kept = serde_json::to_string(&screen.save(None)).unwrap();
    assert!(kept.contains(&id) && !kept.contains("hunter2"), "{kept}");
    assert_eq!(screen.home, sent, "it stays on screen");
}

// [prompt.choice] [prompt.start]
#[test]
fn cached_project_names_work_before_the_first_feed() {
    let mut home = sample::quiet();
    let project = vapor_proto::home::ProjectMatch {
        folder: "/src/orchard.test".into(),
        identity: "known".into(),
    };
    home.choices.projects.push(project.clone());
    let saved = Saved::new(Some(home), Default::default(), None);
    let mut screen = Screen::new(parts(), Some(saved), None);
    screen.input(Input::Paste("Fix orchard.test".into()), 0);
    screen.input(Input::Key(Key::plain(Code::Enter)), 1);
    assert!(screen.effects().into_iter().any(|e| matches!(e,
        Effect::Ask(_,HomeRequest::StartInProject{project:chosen,..}) if *chosen==project)));
}

fn start_from_prompt(screen: &mut Screen, ms: u64) -> (u64, String) {
    screen.input(Input::Paste("Check the build".into()), ms);
    screen.input(Input::Key(Key::plain(Code::Enter)), ms + 10);
    screen
        .effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(number, HomeRequest::Start { key, .. }) => Some((number, key)),
            _ => None,
        })
        .expect("the prompt starts a session")
}

fn preview_of(screen: &mut Screen, id: &str) {
    let frame = screen.frame();
    let mut side = frame.rows.iter().filter(|row| row.region == Region::Side);
    assert!(side.any(|row| row.which == Which::Sessions && row.key == id));
    let mut shaded = frame.rows.iter().filter(|row| row.shown);
    assert_eq!(shaded.next().unwrap().key, id);
    assert!(shaded.all(|row| row.key == id));
    assert_eq!(screen.focus, Which::Prompt);
}

fn point_at_session(screen: &mut Screen, id: &str, ms: u64) {
    let row = screen
        .frame()
        .rows
        .iter()
        .find(|row| row.region != Region::Side && row.which == Which::Sessions && row.key == id)
        .unwrap();
    let point = Input::Point {
        col: row.margins.left,
        row: row.y,
    };
    screen.input(point, ms);
    preview_of(screen, id);
}

// [prompt.start] [screen.rows]
#[test]
fn each_start_previews_its_session_as_soon_as_it_is_listed() {
    for cols in [219, 315] {
        let mut home = sample::morning(0);
        let first = home.sessions.pop().unwrap();
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.resize(cols, 60);
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        preview_of(&mut screen, "s0");
        let listed = |version, session| {
            FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                version,
                sessions: vec![session],
                ..HomeChange::default()
            })))
        };
        // The reply names the session, but it has no row yet.
        let (number, _) = start_from_prompt(&mut screen, 1_000);
        let id = first.id.clone();
        screen.daemon(
            FromDaemon::Reply(number, HomeReply::Started { id: id.clone() }),
            1_100,
        );
        preview_of(&mut screen, "s0");
        screen.daemon(listed(2, first), 2_000);
        preview_of(&mut screen, &id);

        // This time the feed arrives first. The old session still has the newest update.
        let (number, key) = start_from_prompt(&mut screen, 3_000);
        let mut second = sample::busy().sessions.remove(6);
        second.id.clone_from(&key);
        screen.daemon(listed(3, second), 4_000);
        preview_of(&mut screen, &key);
        screen.daemon(
            FromDaemon::Reply(number, HomeReply::Started { id: key.clone() }),
            4_100,
        );
        preview_of(&mut screen, &key);
        // Pointing elsewhere changes the preview. Enter still belongs to the prompt.
        point_at_session(&mut screen, "s0", 4_200);
        screen.input(Input::Key(Key::plain(Code::Enter)), 5_000);
        assert!(screen.effects().iter().any(|effect| matches!(effect,
            Effect::Ask(_, HomeRequest::Open { session, .. }) if session == &key
        )));
    }
}

// [screen.rows] [prompt.start]
#[test]
fn a_started_session_hides_no_request_in_the_lowest_panes() {
    for (cols, rows) in [(40, 3), (80, 3), (80, 5)] {
        for (home, waits) in [(sample::busy(), true), (sample::quiet(), false)] {
            let mut screen = opened(home, true, cols, rows);
            let (number, id) = start_from_prompt(&mut screen, 1_000);
            let started = HomeReply::Started { id: id.clone() };
            screen.daemon(FromDaemon::Reply(number, started), 1_100);
            let shown = text(&mut screen);
            assert_eq!(draft(&screen), "", "{cols}x{rows}\n{shown}");
            assert_eq!(shown.contains("NEEDS YOU"), waits, "{cols}x{rows}\n{shown}");
            assert_eq!(shown.contains("Started"), !waits, "{cols}x{rows}\n{shown}");
            // The next Enter opens it either way.
            screen.input(Input::Key(Key::plain(Code::Enter)), 2_000);
            assert!(screen.effects().iter().any(|effect| matches!(effect,
                Effect::Ask(_, HomeRequest::Open { session, .. }) if session == &id
            )));
        }
    }
}

// [screen.rows] [prompt.start]
#[test]
fn a_started_session_leads_there_beside_a_request_where_a_last_row_stands() {
    for (cols, rows) in [(40, 6), (80, 6), (80, 8), (80, 24), (80, 40), (120, 50)] {
        let mut screen = opened(sample::busy(), true, cols, rows);
        let (number, id) = start_from_prompt(&mut screen, 1_000);
        screen.daemon(FromDaemon::Reply(number, HomeReply::Started { id }), 1_100);
        let shown = text(&mut screen);
        for words in ["NEEDS YOU", "Started"] {
            assert!(shown.contains(words), "{cols}x{rows} {words}\n{shown}");
        }
    }
}

// [screen.tap]
#[test]
fn a_late_start_leaves_the_preview_where_the_person_put_it() {
    for pointer in [true, false] {
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.resize(220, 60);
        let mut home = sample::morning(0);
        let feed = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
        screen.daemon(feed(home.clone()), 0);
        let (number, key) = start_from_prompt(&mut screen, 1_000);
        let keypress = |code| Input::Key(Key::plain(code));
        if pointer {
            point_at_session(&mut screen, "s0", 2_000);
            screen.input(keypress(Code::Char('a')), 2_100);
        } else {
            screen.input(keypress(Code::Right), 2_000);
            assert_eq!(screen.focus, Which::Sessions);
            screen.input(keypress(Code::Esc), 2_100);
        }
        let mut session = sample::busy().sessions.remove(6);
        session.id.clone_from(&key);
        screen.daemon(
            FromDaemon::Reply(number, HomeReply::Started { id: key }),
            3_000,
        );
        home.version += 1;
        home.sessions.push(session);
        screen.daemon(feed(home), 4_000);
        preview_of(&mut screen, if pointer { "s0" } else { "s5" });
    }
}

// [screen.rows] [usage.login]
#[test]
fn a_mission_replaces_only_the_grids_when_usage_has_a_column() {
    for (cols, rows) in [(54, 36), (80, 34), (99, 60), (156, 60)] {
        let mut home = sample::busy();
        home.needs.clear();
        home.sessions.truncate(1);
        home.missions.truncate(1);
        home.usage.logins.truncate(2);
        let ids: Vec<_> = home.usage.logins.iter().map(|l| l.id.clone()).collect();
        let mut screen = opened(home, true, cols, rows);
        let logins = |screen: &mut Screen| {
            let rows = filled(screen.frame()).filter(|row| row.region == Region::Main);
            let keys: HashSet<_> = rows.map(|row| row.key.clone()).collect();
            ids.iter().filter(|id| keys.contains(*id)).count()
        };
        let shown = if cols < 92 { 0 } else { 2 };
        assert_eq!(logins(&mut screen), shown, "{cols}x{rows}");
        columns::tap(&mut screen, "mission m0", 1_000);
        let detail = text(&mut screen);
        assert!(detail.contains("Pause"), "{cols}x{rows}\n{detail}");
        assert_eq!(logins(&mut screen), shown, "{cols}x{rows}\n{detail}");
        assert_eq!(detail.contains("USAGE"), cols >= 92, "{detail}");
        press(&mut screen, Code::Esc, 2_000);
        assert!(text(&mut screen).contains("USAGE"));
    }
}

// [screen.rows] [missions.list]
#[test]
fn right_on_a_mission_keeps_the_request_and_the_logins_in_a_tall_pane() {
    let mut home = sample::busy();
    home.needs.truncate(1);
    home.missions.truncate(1);
    let mut screen = Screen::new(parts(), None, None);
    screen.clock(sample::NOW, 0);
    screen.resize(219, 60);
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
    screen.frame();
    let key = |code| Input::Key(Key::plain(code));
    // Cross the grid to the first mission.
    for (ms, code) in [
        (1_000, Code::Right),
        (2_000, Code::End),
        (3_000, Code::Down),
    ] {
        screen.input(key(code), ms);
        screen.frame();
    }
    let before = screen.frame().clone();
    let mission = &before.rows[before.target().unwrap()];
    assert_eq!(mission.key, "m0");
    screen.input(key(Code::Right), 4_000);
    let after = screen.frame();
    let main = |row: &&Row| row.region == Region::Main;
    let requests = |frame: &Frame| {
        frame
            .rows
            .iter()
            .filter(main)
            .filter(|r| r.which == Which::Queue)
            .map(|r| (r.y, r.key.clone()))
            .collect::<Vec<_>>()
    };
    assert!(!requests(&before).is_empty());
    assert_eq!(requests(after), requests(&before));
    assert_eq!(after.rows[after.target().unwrap()].region, Region::Side);
    assert!(
        after
            .rows
            .iter()
            .any(|r| r.region == Region::Tiles && r.key == mission.key && r.y == mission.y)
    );
    assert!(
        after
            .rows
            .iter()
            .filter(main)
            .any(|r| r.which == Which::Usage && r.key == "claude-b")
    );
    let text = Canvas::new(after, 60, &Theme::default()).grid.text();
    for words in ["Pause", "Archive", " clb "] {
        assert!(text.contains(words), "{words} missing\n{text}");
    }
}

// [screen.widths]
#[test]
fn one_heading_spans_the_tiles_and_search_takes_space_only_while_open() {
    for (cols, rows, heading) in [(360, 93, 3), (219, 60, 3), (219, 24, 1)] {
        let mut screen = opened(sample::busy(), true, cols, rows);
        for finds in [false, true] {
            if finds {
                let find = Key {
                    ctrl: true,
                    ..Key::plain(Code::Char('f'))
                };
                screen.input(Input::Key(find), 1_000);
            }
            let top = heading + u16::from(finds && heading == 1);
            let rows = screen.frame().rows.iter();
            let rows = rows.filter(|row| row.region == Region::Tiles);
            let (above, tiles): (Vec<&Row>, Vec<&Row>) = rows.partition(|row| row.y < top);
            let from = tiles.iter().map(|row| row.margins.across().start).min();
            let end = tiles.iter().map(|row| row.margins.across().end).max();
            let above = above.into_iter();
            let (head, field): (Vec<&Row>, Vec<&Row>) = above.partition(|row| row.key == HEAD);
            assert_eq!(
                head.len(),
                usize::from(top) - usize::from(finds),
                "{cols} columns"
            );
            for row in &head {
                assert_eq!(row.margins.across(), from.unwrap()..end.unwrap());
            }
            assert_eq!(head[0].lit, finds);
            assert_eq!(field.len(), usize::from(finds));
            assert!(field.iter().all(|row| row.cursor.is_some()));
            assert_eq!(tiles.iter().map(|row| row.y).min(), Some(top));
        }
    }
}

const ASKS: Code = Code::Char('?');

/// The part whose heading has the heavy line. Exactly one has it.
fn lit(screen: &mut Screen) -> Which {
    let rows = screen.frame().rows.iter();
    let lit = rows.filter(|row| row.form == Form::Rule && row.lit);
    let lit: Vec<_> = lit.map(|row| row.which).collect();
    assert_eq!(lit.len(), 1, "{lit:?}");
    lit[0]
}

// [screen.rows]
#[test]
fn the_arrows_reach_every_part_and_the_heavy_line_goes_along() {
    let sizes = [(36, 24), (54, 24), (54, 40), (54, 60), (104, 39), (315, 87)];
    for (cols, rows) in sizes {
        let mut screen = opened(sample::busy(), true, cols, rows);
        let walk = |screen: &mut Screen, code, from: u64| {
            let mut way = vec![lit(screen)];
            for nth in 0..60 {
                press(screen, code, from + 1_000 * nth);
                let here = lit(screen);
                assert_eq!(here, screen.focus, "{cols}x{rows}");
                if way.last() != Some(&here) {
                    way.push(here);
                }
            }
            way
        };
        let mut down = walk(&mut screen, Code::Down, 1_000);
        let mut order = vec![
            Which::Prompt,
            Which::Queue,
            Which::Sessions,
            Which::Missions,
        ];
        order.insert(if screen.has_tiles() { 2 } else { 4 }, Which::Usage);
        assert_eq!(down, order, "{cols}x{rows}");
        down.reverse();
        assert_eq!(walk(&mut screen, Code::Up, 100_000), down, "{cols}x{rows}");
    }
}

// [screen.rows]
#[test]
fn nothing_gets_lost_while_the_headings_get_tall_and_short_again() {
    let down = |times| vec![Key::plain(Code::Down); times];
    let find = Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    };
    let ways = [
        ("a text", vec![]),
        ("the models", vec![Key::plain(Code::Tab)]),
        ("a row", down(2)),
        ("the last row", down(60)),
        ("all sessions", vec![find, Key::plain(Code::Down)]),
        ("the keys", [down(2), vec![Key::plain(ASKS)]].concat()),
    ];
    let days: [fn() -> Home; 3] = [sample::busy, sample::quiet, || sample::many(40)];
    for home in days {
        for (name, keys) in &ways {
            let mut screen = opened(home(), true, 54, 24);
            let tall = (24..99).find(|rows| {
                screen.resize(54, *rows);
                screen.frame();
                screen.tall
            });
            let tall = tall.expect("a pane that is high enough");
            screen.resize(54, tall - 1);
            screen.input(Input::Paste("Fix it".into()), 500);
            for (nth, key) in (1..).zip(keys) {
                screen.input(Input::Key(*key), nth * 1_000);
            }
            let seen = |screen: &mut Screen, rows| {
                screen.resize(54, rows);
                let frame = screen.frame();
                let main = frame.main().map(|at| frame.rows[at].key.clone());
                (main, draft(screen), screen.help.is_some(), screen.focus)
            };
            let before = seen(&mut screen, tall - 1);
            let words = text(&mut screen);
            assert_eq!(seen(&mut screen, tall + 1), before, "{name} at {tall}");
            assert_eq!(seen(&mut screen, tall - 1), before, "{name} at {tall}");
            assert_eq!(text(&mut screen), words, "{name} at {tall}");
        }
    }
}

/// The page with the keys is open.
fn has_keys(screen: &mut Screen) -> bool {
    text(screen).contains("KEYS")
}

// [screen.tap] [screen.guard] [screen.letters]
#[test]
fn a_bug_draft_only_opens_from_the_visible_keys() {
    for (cols, rows) in [(30, 24), (40, 9), (40, 24), (60, 24), (80, 24), (128, 24)] {
        for click in [false, true] {
            let mut screen = opened(sample::busy(), true, cols, rows);
            let key = Input::Key(Key {
                ctrl: true,
                ..Key::plain(Code::Char('b'))
            });
            screen.input(key.clone(), 500);
            assert!(!screen.effects().contains(&Effect::Bug));
            let before = draft(&screen);
            press(&mut screen, ASKS, 1_000);
            let words = text(&mut screen);
            assert!(words.contains("GitHub"), "{cols}: {words}");
            let tap = screen
                .frame()
                .rows
                .iter()
                .find_map(|row| {
                    let spot = row
                        .spots
                        .iter()
                        .find(|s| s.tap.as_ref().is_some_and(|t| t.0 == "bug"))?;
                    Some(Input::Tap {
                        col: spot.x,
                        row: row.y,
                    })
                })
                .unwrap();
            if click {
                screen.input(tap.clone(), 1_100);
                assert!(!screen.effects().contains(&Effect::Bug));
                press(&mut screen, ASKS, 3_000);
            }
            screen.input(if click { tap } else { key.clone() }, 4_000);
            assert!(!screen.effects().contains(&Effect::Bug), "{cols}");
            let preview = text(&mut screen);
            let foot = preview.lines().last().unwrap();
            assert!(foot.contains("Esc") && foot.contains("GITHUB"), "{preview}");
            if rows >= 24 {
                for words in ["Steps to reproduce", "Expected", "Actual"] {
                    assert!(preview.contains(words), "{cols}: {preview}");
                }
            }
            // A repeated shortcut or an Enter already on the way can't open a browser.
            screen.input(key, 4_100);
            assert!(!screen.effects().contains(&Effect::Bug));
            assert!(!press(&mut screen, Code::Enter, 4_180).contains(&Effect::Bug));
            // The requests behind the preview can change while a person reads it.
            screen.daemon(all(sample::quiet()), 4_800);
            assert_eq!(text(&mut screen), preview);
            screen.daemon(all(sample::busy()), 5_000);
            assert_eq!(text(&mut screen), preview);
            assert!(!screen.effects().contains(&Effect::Bug));
            let open = if click {
                screen
                    .frame()
                    .rows
                    .iter()
                    .find_map(|row| {
                        let spot = row
                            .spots
                            .iter()
                            .find(|s| s.tap.as_ref().is_some_and(|t| t.0 == "open-bug"))?;
                        Some(Input::Tap {
                            col: spot.x,
                            row: row.y,
                        })
                    })
                    .expect("the visible action opens GitHub")
            } else {
                Input::Key(Key::plain(Code::Enter))
            };
            screen.input(open, 5_500);
            assert_eq!(screen.effects(), [Effect::Bug], "{cols}");
            assert!(!has_keys(&mut screen));
            assert_eq!(draft(&screen), before);
        }
    }
}

// [screen.letters]
#[test]
fn a_short_bug_preview_scrolls_and_cancels_without_typing_into_the_prompt() {
    let mut screen = opened(sample::busy(), true, 40, 9);
    let before = draft(&screen);
    press(&mut screen, ASKS, 1_000);
    let shortcut = Input::Key(Key {
        ctrl: true,
        ..Key::plain(Code::Char('b'))
    });
    screen.input(shortcut.clone(), 1_500);
    assert!(!screen.effects().contains(&Effect::Bug));
    assert!(text(&mut screen).contains("Esc back"));
    assert!(press(&mut screen, Code::Esc, 1_800).is_empty());
    assert!(text(&mut screen).contains("4 need you"));
    screen.input(shortcut, 1_900);
    assert!(!screen.effects().contains(&Effect::Bug));
    assert!(text(&mut screen).contains("Public issue"));
    screen.input(Input::Paste("PRIVATE_USER_TEXT".into()), 2_000);
    for at in 3..8 {
        assert!(press(&mut screen, Code::PageDown, at * 1_000).is_empty());
    }
    assert!(text(&mut screen).contains("policy"));
    screen.resize(100, 30);
    let shown = text(&mut screen);
    assert!(
        shown.contains("github.com/vaportown/vapor/security/policy"),
        "{shown}"
    );
    assert!(!shown.contains("PRIVATE_USER_TEXT"));
    assert!(press(&mut screen, Code::Esc, 8_000).is_empty());
    assert!(has_keys(&mut screen));
    assert!(press(&mut screen, Code::Esc, 9_000).is_empty());
    assert_eq!(draft(&screen), before);
}

// [screen.letters]
#[test]
fn a_question_mark_shows_the_keys_where_no_text_is() {
    for (down, cols, rows) in [(0, 54, 40), (1, 54, 24), (1, 156, 82), (5, 104, 39)] {
        let mut screen = opened(sample::busy(), true, cols, rows);
        for nth in 0..down {
            press(&mut screen, Code::Down, 100 + nth);
        }
        let before = text(&mut screen);
        for (nth, close) in (1_u64..).zip([Code::Esc, Code::Enter, ASKS]) {
            assert!(press(&mut screen, ASKS, 5_000 * nth).is_empty());
            assert!(has_keys(&mut screen), "{cols}x{rows} after {down}");
            // Right after the first one, a second question mark could still be a text.
            let sent = press(&mut screen, close, 5_000 * nth + 1_000);
            assert!(sent.is_empty(), "it only closes: {sent:?}");
            assert_eq!(text(&mut screen), before);
        }
        // Enter that is held down doesn't press the button that the page hid.
        press(&mut screen, ASKS, 30_000);
        press(&mut screen, Code::Enter, 31_000);
        assert!(press(&mut screen, Code::Enter, 31_100).is_empty());

        // A tap closes it too, wherever it lands.
        press(&mut screen, ASKS, 40_000);
        screen.input(Input::Tap { col: 5, row: 9 }, 41_000);
        assert_eq!(text(&mut screen), before);
    }
}

// [screen.letters]
#[test]
fn a_question_mark_in_a_text_is_a_letter() {
    let mut screen = opened(sample::busy(), true, 54, 40);
    press(&mut screen, Code::Char('a'), 1_000);
    press(&mut screen, ASKS, 3_000);
    assert_eq!(
        (draft(&screen), has_keys(&mut screen)),
        ("a?".into(), false)
    );

    // It can also be the first letter, wherever the highlight is.
    for (down, start) in [(0, 0), (1, 10_000)] {
        let mut screen = opened(sample::busy(), true, 54, 40);
        for _ in 0..down {
            press(&mut screen, Code::Down, start + 100);
        }
        press(&mut screen, ASKS, start + 1_000);
        assert!(has_keys(&mut screen));
        press(&mut screen, Code::Char('a'), start + 1_200);
        press(&mut screen, Code::Char('b'), start + 1_300);
        assert_eq!(
            (draft(&screen), has_keys(&mut screen)),
            ("?ab".into(), false)
        );
    }

    // Whoever has read the page starts with the next letter.
    let mut screen = opened(sample::busy(), true, 54, 40);
    press(&mut screen, ASKS, 1_000);
    press(&mut screen, Code::Char('b'), 9_000);
    assert_eq!((draft(&screen), has_keys(&mut screen)), ("b".into(), false));
}

#[test]
fn a_key_that_the_page_names_works_from_there() {
    let mut screen = opened(sample::busy(), true, 54, 40);
    press(&mut screen, ASKS, 1_000);
    press(&mut screen, Code::Tab, 9_000);
    assert!(text(&mut screen).contains("MODELS"));
}

// [screen.letters]
#[test]
fn a_slash_among_the_rows_searches_the_sessions() {
    for (cols, rows) in [(54, 40), (156, 82)] {
        let mut screen = opened(sample::busy(), true, cols, rows);
        press(&mut screen, Code::Down, 1_000);
        assert_eq!(screen.focus, Which::Queue);
        press(&mut screen, Code::Char('/'), 2_000);
        for (nth, letter) in (0..).zip("lock".chars()) {
            press(&mut screen, Code::Char(letter), 3_000 + nth);
        }
        assert_eq!((screen.focus, draft(&screen)), (Which::Sessions, "".into()));
        assert!(text(&mut screen).contains("lock"));

        // In the prompt it is a letter, and so it is where no session can be found.
        let mut screen = opened(sample::busy(), true, cols, rows);
        press(&mut screen, Code::Char('/'), 1_000);
        assert_eq!((screen.focus, draft(&screen)), (Which::Prompt, "/".into()));
    }
}

// [screen.rows] [sessions.count]
#[test]
fn a_few_sessions_stay_in_view_in_every_low_pane() {
    // At 92 columns the lists share the screen with the grid.
    let sizes = [(54, 24), (54, 38), (92, 38), (104, 39), (54, 40), (91, 45)];
    let asked = [(36, 24)].into_iter().chain(sizes);
    let quiet = [(80, 30)].into_iter().chain(sizes).map(|at| (at, false));
    for ((cols, rows), asked) in asked.map(|at| (at, true)).chain(quiet) {
        let mut home = sample::busy();
        if !asked {
            home.needs.clear();
        }
        let ids: Vec<_> = home.sessions.iter().map(|s| s.id.clone()).collect();
        let mut screen = opened(home, true, cols, rows);
        let lists = filled(screen.frame()).filter(|row| row.region != Region::Side);
        let keys: HashSet<_> = lists.map(|row| row.key.clone()).collect();
        let shown = ids.iter().filter(|id| keys.contains(*id)).count();
        let text = text(&mut screen);
        let minimum = if rows == 24 { 2 } else { 4 };
        assert!(shown >= minimum, "{shown} at {cols}x{rows}\n{text}");
        assert!(text.contains("MISSIONS"), "{text}");
        assert_eq!(text.contains("Allow once"), asked, "{cols}x{rows}\n{text}");
        let usage = if cols == 36 { "Usage" } else { "USAGE" };
        assert!(text.contains(usage), "{cols}x{rows}\n{text}");
    }
}

// [screen.rows] [missions.list]
#[test]
fn a_mission_has_a_row_where_headings_just_got_tall() {
    for (cols, logins) in [(60, 3), (104, 3), (80, 8)] {
        for rows in 38..=50 {
            let mut home = sample::busy();
            home.needs.truncate(2);
            home.sessions.truncate(5);
            home.missions.truncate(1);
            home.usage.logins.truncate(logins);
            let mut screen = opened(home, true, cols, rows);
            let shown = filled(screen.frame()).any(|row| row.key == "m0");
            assert!(shown, "{cols}x{rows}\n{}", text(&mut screen));
        }
    }
}

// [screen.fast]
#[test]
fn a_low_tile_asks_what_goes_on_and_a_high_one_for_the_words_too() {
    let asks = |cols, rows| {
        let mut screen = opened(sample::busy(), true, cols, rows);
        screen.frame();
        screen.settle(1_000);
        let mut effects = screen.effects().into_iter();
        let look = effects.find_map(|effect| match effect {
            Effect::Ask(_, HomeRequest::Look { sessions, rows, .. }) => Some((sessions, rows)),
            _ => None,
        });
        let (sessions, rows) = look.unwrap();
        let has = |ids: &[String]| ["s0", "s7"].map(|id| ids.iter().any(|has| has == id));
        (has(&sessions), has(&rows))
    };
    assert_eq!(asks(219, 59), ([false; 2], [true; 2]));
    assert_eq!(asks(360, 93), ([true; 2], [false; 2]));
}

// [screen.fast] [sessions.chapters]
#[test]
fn narrow_preview_requests_words_before_the_first_chapter() {
    let asks = |screen: &mut Screen, ms| {
        screen.frame();
        screen.settle(ms);
        screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(_, HomeRequest::Look { sessions, rows, .. }) => Some((sessions, rows)),
                _ => None,
            })
            .unwrap()
    };
    for cols in [40, 60, 80] {
        let mut home = sample::busy();
        home.needs.clear();
        home.chapters.clear();
        let mut recent = home
            .recent
            .iter()
            .find(|r| r.session == "s1")
            .unwrap()
            .clone();
        home.recent.clear();
        let version = home.version + 1;
        let mut screen = opened(home, true, cols, 40);
        let id = recent.session.clone();
        let (words, rows) = asks(&mut screen, 1_000);
        assert!(words.is_empty() && rows.contains(&id));
        press(&mut screen, Code::Down, 1_050);
        assert_eq!(screen.focus, Which::Sessions);
        // Opening the reader dispatches the request in this turn.
        screen.input(Input::Key(Key::plain(Code::Enter)), 1_500);
        assert_eq!(screen.reading_session(), Some(id.as_str()));
        let (words, rows) = asks(&mut screen, 2_000);
        assert_eq!(words, [id.as_str()]);
        assert!(!rows.contains(&id));
        let mut answer = recent.moments.pop().unwrap();
        answer.kind = vapor_proto::home::MomentKind::Said;
        answer.text = "Tests passed".into();
        recent.moments = vec![answer];
        let change = HomeChange {
            version,
            recent: vec![recent],
            ..HomeChange::default()
        };
        screen.daemon(
            FromDaemon::Event(HomeEvent::Change(Box::new(change))),
            2_100,
        );
        let shown = text(&mut screen);
        assert!(shown.contains("Tests passed"), "{cols}\n{shown}");
        press(&mut screen, Code::Esc, 2_500);
        let (words, rows) = asks(&mut screen, 3_000);
        assert!(words.is_empty() && rows.contains(&id));
        assert!(!text(&mut screen).contains("Tests passed"));
    }
}

// [screen.guard] [sessions.open]
#[test]
fn enter_never_opens_what_took_the_place_of_a_session_that_ended() {
    let mut home = sample::busy();
    home.needs.clear();
    let mut screen = opened(home.clone(), true, 80, 40);
    press(&mut screen, Code::Down, 1_000);
    let mut ended = |home: &mut Home, nth: usize, ms| {
        let id = home.sessions[nth].id.clone();
        home.sessions[nth].state = SessionState::Closed;
        home.sessions[nth].place = Place::Nowhere;
        home.version += 1;
        screen.daemon(all(home.clone()), ms);
        screen.settle(ms);
        screen.frame();
        // The person has aimed at the one that ended.
        press(&mut screen, Code::Enter, ms + 399);
        assert_eq!(screen.reading_session(), None);
        screen.frame();
        press(&mut screen, Code::Enter, ms + 900);
        let now = screen.reading_session().map(str::to_owned);
        assert_ne!(now, Some(id));
        press(&mut screen, Code::Esc, ms + 1500);
        now
    };
    assert_eq!(ended(&mut home, 1, 2_000), Some("s2".into()));
    assert_eq!(ended(&mut home, 2, 5_000), Some("s3".into()));
}

// [screen.fast]
#[test]
fn a_row_shows_nothing_that_the_screen_stopped_asking_about() {
    let mut home = sample::busy();
    let mut screen = opened(home.clone(), true, 80, 40);
    screen.frame();
    screen.settle(1_000);
    // The sessions have closed by the time the feed starts again, and a search finds them.
    let mut sessions = std::mem::take(&mut home.sessions);
    for session in &mut sessions {
        session.state = SessionState::Closed;
    }
    home.version += 1;
    screen.daemon(all(home), 2_000);
    screen.frame();
    screen.effects();
    let find = Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    };
    screen.input(Input::Key(find), 3_000);
    screen.frame();
    let asked = screen
        .effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(number, HomeRequest::FindClosed { .. }) => Some(number),
            _ => None,
        });
    let found = HomeReply::Found {
        sessions,
        chapters: Vec::new(),
    };
    screen.daemon(FromDaemon::Reply(asked.unwrap(), found), 3_000);
    let words = "PR #402 merged";
    let before = text(&mut screen);
    assert!(before.contains(words), "{before}");
    screen.settle(4_000);
    let after = text(&mut screen);
    assert!(!after.contains(words), "{after}");
}

// [screen.foot] [screen.guard] [screen.widths]
#[test]
fn the_wake_switch_and_its_label_share_one_guarded_action() {
    use vapor_proto::home::{Wake, WakeMode::*, WakeSupport};
    for cols in [27, 30, 40, 60, 80, 120, 240] {
        for (mode, to, which) in [
            (Automatic, Awake, 0),
            (Awake, Automatic, 0),
            (Awake, Unlocked, 1),
            (Unlocked, Awake, 1),
            (Unlocked, Automatic, 0),
        ] {
            let mut home = sample::quiet();
            home.wake = Wake {
                mode,
                support: WakeSupport::Display,
            };
            let mut screen = opened(home, true, cols, 24);
            screen.input(Input::Paste("Keep this draft".into()), 0);
            let before = draft(&screen);
            let row = screen
                .frame()
                .rows
                .iter()
                .find(|r| {
                    r.spots
                        .iter()
                        .any(|s| matches!(s.what, What::Switch { .. }))
                })
                .unwrap();
            let switches: Vec<_> = row
                .spots
                .iter()
                .filter(|s| matches!(s.what, What::Switch { .. }))
                .collect();
            assert_eq!(
                switches.len(),
                if mode == Automatic { 1 } else { 2 },
                "{cols} {mode:?}"
            );
            let spot = switches[which];
            let label = row
                .spots
                .iter()
                .find(|s| matches!(s.what, What::Words(..)) && s.tap == spot.tap)
                .unwrap();
            let input = Input::Tap {
                col: spot.x + 2,
                row: row.y,
            };
            let repeated = Input::Tap {
                col: label.x,
                row: row.y,
            };
            screen.effects();
            for (ms, input) in [(10, input.clone()), (600, input), (650, repeated)] {
                screen.input(input, ms);
                screen.frame();
                let asks: Vec<_> = screen
                    .effects()
                    .into_iter()
                    .filter_map(|e| match e {
                        Effect::Ask(_, HomeRequest::SetWake { from, to }) => Some((from, to)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(asks, if ms == 600 { vec![(mode, to)] } else { vec![] });
            }
            assert_eq!(draft(&screen), before);
        }
    }
}

// [screen.foot] [screen.guard]
#[test]
fn wake_shortcuts_wait_for_the_service_and_match_the_pictures() {
    use crate::pictures::Picture;
    use vapor_proto::home::{WakeMode::*, WakeSupport};
    let mut home = sample::quiet();
    home.wake.support = WakeSupport::Display;
    let mut screen = opened(home.clone(), true, 80, 24);
    assert!(text(&mut screen).contains("F12 Keep awake [○─]"));
    let change = |screen: &mut Screen, ms, shift| {
        let key = Key {
            shift,
            ..Key::plain(Code::F12)
        };
        screen.input(Input::Key(key), ms);
        screen.frame();
        screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(n, HomeRequest::SetWake { from, to }) => Some((n, from, to)),
                _ => None,
            })
    };
    assert_eq!(change(&mut screen, 500, true), None);
    let (n, from, to) = change(&mut screen, 1_000, false).unwrap();
    assert_eq!((from, to), (Automatic, Awake));
    assert_eq!(change(&mut screen, 1_500, false), None);
    // The feed can arrive before the answer to the request.
    home.wake.mode = Awake;
    home.version += 1;
    screen.daemon(all(home.clone()), 1_700);
    screen.settle(1_900);
    screen.frame();
    assert_eq!(change(&mut screen, 2_300, true), None);
    screen.daemon(FromDaemon::Reply(n, HomeReply::Done), 2_400);
    assert!(text(&mut screen).contains("Awake until you turn it off."));
    let theme = Theme {
        colors: Some(Colors {
            ink: Rgb([20; 3]),
            paper: Rgb([250; 3]),
        }),
        pictures: true,
        ..Theme::default()
    };
    let canvas = Canvas::new(screen.frame(), 24, &theme);
    let switches: Vec<_> = canvas
        .pictures
        .iter()
        .filter_map(|shown| match shown.picture {
            Picture::Switch { on, .. } => Some(on),
            _ => None,
        })
        .collect();
    assert_eq!(switches, [true, false]);
    let (lost, from, to) = change(&mut screen, 3_000, true).unwrap();
    assert_eq!((from, to), (Awake, Unlocked));
    screen.daemon(
        FromDaemon::Offline {
            words: "Disconnected".into(),
            stuck: true,
        },
        3_100,
    );
    screen.settle(3_500);
    assert!(!text(&mut screen).contains("Keep awake ["));
    // After a lost reply, use the live feed. A late reply cannot change the new screen.
    home.wake.mode = Unlocked;
    home.version += 1;
    screen.daemon(all(home.clone()), 3_600);
    screen.frame();
    screen.daemon(FromDaemon::Reply(lost, HomeReply::Done), 3_700);
    let (_, from, to) = change(&mut screen, 4_100, false).unwrap();
    assert_eq!((from, to), (Unlocked, Automatic));
    home.wake = Default::default();
    home.version += 1;
    screen.daemon(all(home), 4_600);
    assert!(!text(&mut screen).contains("Keep awake ["));
    assert_eq!(change(&mut screen, 5_100, false), None);
}

// [screen.restart] [screen.widths] Updates never take focus or become requests.
#[test]
fn update_notices_yield_to_input_and_disappear_when_withdrawn() {
    for width in [40, 60, 80, 120] {
        let mut home = sample::quiet();
        home.update = Update::Available {
            version: "1.2.3".into(),
            command: "vapor update".into(),
        };
        let mut screen = opened(home.clone(), true, width, 24);
        let first = text(&mut screen);
        assert!(first.contains("1.2.3 available"), "{width}: {first}");
        assert!(screen.home.needs.is_empty());
        screen.settle(10_001);
        assert!(!text(&mut screen).contains("1.2.3"));
        press(&mut screen, Code::Char('?'), 11_000);
        let help = text(&mut screen);
        assert!(help.contains("vapor update"), "{width}: {help}");
        screen.daemon(all(sample::quiet()), 12_000);
        assert!(!text(&mut screen).contains("1.2.3"));
        press(&mut screen, Code::Esc, 13_000);
        screen.daemon(all(home.clone()), 14_000);
        press(&mut screen, Code::Char('x'), 15_000);
        assert_eq!(draft(&screen), "x");
        assert!(!text(&mut screen).contains("1.2.3"));
        home.update = Update::Installed {
            version: "1.2.3".into(),
        };
        screen.daemon(all(home), 16_000);
        assert_eq!(draft(&screen), "x");
        assert!(!text(&mut screen).contains("1.2.3"));
    }
}

// [screen.tap] [screen.widths]
#[test]
fn help_pages_by_tap_without_closing_or_changing_the_draft() {
    for width in [27, 40, 80] {
        let mut screen = opened(sample::quiet(), true, width, 14);
        screen.frame();
        press(&mut screen, Code::Char('?'), 1_000);
        let first = text(&mut screen);
        for (ms, action) in [(1_500, "Next"), (2_000, "End"), (2_500, "Top")] {
            let input = screen
                .frame()
                .rows
                .iter()
                .find_map(|row| {
                    let spot = row
                        .spots
                        .iter()
                        .find(|s| s.tap.as_ref().is_some_and(|t| t.0 == action))?;
                    Some(Input::Tap {
                        col: spot.x + 1,
                        row: row.y,
                    })
                })
                .unwrap_or_else(|| panic!("{width} {action} {first}"));
            screen.input(input, ms);
            let page = text(&mut screen);
            assert_eq!(page == first, action == "Top", "{width} {action} {page}");
            assert!(screen.help.is_some());
        }
        press(&mut screen, Code::Esc, 3_000);
        assert_eq!(draft(&screen), "");
    }
}

#[test]
fn what_fills_a_small_pane_says_that_something_needs_the_person() {
    let find = Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    };
    // The open list of sessions, and the board.
    for (key, rows) in [(find, 24), (Key::plain(Code::Tab), 12)] {
        let mut home = sample::busy();
        let mut needs = std::mem::take(&mut home.needs);
        // The row of a session says what it asks, and that would change here, too.
        needs.iter_mut().for_each(|need| need.session = None);
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 3_600);
        screen.resize(80, rows);
        let mut ask = |screen: &mut Screen, count: usize, ms| {
            home.version += 1;
            home.needs = needs[..count].to_vec();
            let all = HomeEvent::All(Box::new(home.clone()));
            screen.daemon(FromDaemon::Event(all), ms);
            let text = Canvas::new(screen.frame(), rows, &Theme::default())
                .grid
                .text();
            // The line at the edge says how long the list is.
            text.lines()
                .map(|row| row.trim_end_matches([' ', '▕']).to_owned())
                .collect::<Vec<_>>()
        };
        ask(&mut screen, 0, 0);
        screen.input(Input::Key(key), 1_000);
        let before = ask(&mut screen, 0, 2_000);
        let line = usize::from(rows) - 2;
        assert_ne!(before[line - 1], "", "it fills the pane");
        assert!(before[line].contains("Next"), "{before:?}");
        for (count, words) in [(1, " ! 1 needs you"), (3, " ! 3 need you")] {
            let now = ask(&mut screen, count, 3_000);
            assert_eq!(now[..line], before[..line]);
            assert!(
                now[line].contains("Next") && now[line].ends_with(&format!("{words} ──")),
                "{}",
                now[line]
            );
        }
        // It leads to the first one.
        let tap = Input::Tap {
            col: 70,
            row: rows - 2,
        };
        screen.input(tap, 4_000);
        let frame = screen.frame();
        let target = &frame.rows[frame.target().unwrap()];
        let first = (Which::Queue, queue::key(&needs[0]));
        assert_eq!((target.which, target.key.clone()), first);
        assert!(!screen.board && !screen.parts[Which::Sessions as usize].open());
    }
    // A pane without room for that line says it in the last row.
    let mut screen = opened(sample::busy(), true, 54, 8);
    assert!(text(&mut screen).ends_with("↵ start\n"));
    press(&mut screen, Code::Tab, 1_000);
    let words = text(&mut screen);
    assert!(words.ends_with(" ! 4 need you\n"), "{words}");
    screen.input(Input::Tap { col: 50, row: 7 }, 9_000);
    screen.frame();
    assert_eq!((screen.board, screen.focus), (false, Which::Queue));
}

// [screen.widths] [screen.foot]
#[test]
fn the_last_row_ends_under_the_preview_and_without_one_under_the_prompt() {
    for (cols, rows) in [(92, 39), (104, 39), (156, 82), (315, 87)] {
        let ends = |home: Home| {
            let mut screen = opened(home, true, cols, rows);
            let text = text(&mut screen);
            let (side, main) = (
                screen
                    .columns
                    .side
                    .unwrap_or_else(|| screen.columns.foot(true)),
                screen.columns.main,
            );
            let end = text.lines().last().unwrap().chars().count();
            (
                end,
                usize::from(side.left + side.width),
                usize::from(main.left + main.width),
            )
        };
        let (busy, side, _) = ends(sample::busy());
        assert_eq!(busy, side, "{cols}x{rows}");
        let (quiet, _, main) = ends(sample::quiet());
        assert_eq!(quiet, main, "{cols}x{rows}");
    }
}

// [screen.foot]
#[test]
fn the_words_above_the_last_row_end_with_it() {
    for (cols, rows) in [(54, 30), (156, 82), (315, 87)] {
        let mut screen = opened(sample::busy(), true, cols, rows);
        press(&mut screen, Code::Char('?'), 1_000);
        let shown = text(&mut screen);
        let lines: Vec<_> = shown.lines().rev().take(2).collect();
        let end = |line: &str, word: &str| {
            let (before, _) = line.split_once(word).unwrap_or_else(|| panic!("{shown}"));
            before.chars().count() + word.len()
        };
        // Two cells of the line stand behind the words, like in a heading.
        assert_eq!(end(lines[1], "need you") + 2, end(lines[0], "close"));
        assert_eq!(lines[1].chars().count(), usize::from(cols), "{shown}");
    }
}

/// A screen with the parts that ship, after the daemon's first answer.
fn on_a_day(home: Home, cols: u16, rows: u16) -> Screen {
    let mut screen = Screen::new(parts(), None, None);
    screen.clock(sample::NOW, 0);
    screen.resize(cols, rows);
    screen.daemon(all(home), 0);
    screen
}

/// The requests that got an answer.
fn answered(effects: &[Effect]) -> Vec<&str> {
    let ids = effects.iter().filter_map(|effect| match effect {
        Effect::Ask(_, HomeRequest::Answer { need, .. }) => Some(need.as_str()),
        _ => None,
    });
    ids.collect()
}

// [screen.rows]
#[test]
fn each_of_twenty_requests_opens_with_its_answers_in_view() {
    let titles = [
        "a".into(),
        "👩‍🚀 鍵を回す 🇧🇷".into(),
        "Rotate the keys ".repeat(5),
    ];
    for (cols, rows) in [(36, 20), (54, 24), (54, 40), (104, 39), (156, 82)] {
        let mut home = sample::busy();
        let some = std::mem::take(&mut home.needs);
        let needs = (0..20).map(|n| Need {
            id: format!("n{n}"),
            from: titles[n % titles.len()].clone(),
            ..some[n % some.len()].clone()
        });
        home.needs = needs.collect();
        let mut screen = on_a_day(home, cols, rows);
        for n in 0..20 {
            press(&mut screen, Code::Down, 1_000 * (n + 1));
            let own = format!("n{n} ");
            let frame = screen.frame();
            let main = &frame.rows[frame.main().unwrap()];
            assert!(main.key.starts_with(&own), "{cols}x{rows}: {}", main.key);
            let has = |tone| {
                frame.rows.iter().any(|row| {
                    let mut spots = row.spots.iter();
                    let same = |spot: &Spot| matches!(&spot.what, What::Words(_, t) if *t == tone);
                    row.region == Region::Main && row.key.starts_with(&own) && spots.any(same)
                })
            };
            assert!(has(Tone::Title), "{cols}x{rows}: the title of {n}");
            let answers = main.cursor.is_some() || has(Tone::On);
            assert!(answers, "{cols}x{rows}: the answers of {n}");
            if main.cursor.is_none() {
                // Down visits each wrapped row before the next request.
                let choices: Vec<_> = frame.rows.iter().filter(|row| {
                    row.region == Region::Main && row.key.starts_with(&own)
                        && row.spots.iter().any(|s| s.tap.is_some()
                            && matches!(&s.what, What::Words(t, _) if crate::layout::is_pill(t.as_str())))
                }).map(|row| row.y).collect();
                for (step, y) in choices.into_iter().enumerate().skip(1) {
                    let effects = press(&mut screen, Code::Down, 1_000 * (n + 1) + step as u64);
                    assert!(answered(&effects).is_empty());
                    assert!(
                        screen.frame().rows.iter().any(|row| {
                            row.y == y
                                && row.key.starts_with(&own)
                                && row
                                    .spots
                                    .iter()
                                    .any(|s| matches!(s.what, What::Words(_, Tone::On)))
                        }),
                        "{cols}x{rows}: request {n} row {y}"
                    );
                }
            }
        }
        press(&mut screen, Code::Down, 30_000);
        assert_ne!(screen.focus, Which::Queue, "{cols}x{rows}");
    }
}

// [screen.rows]
#[test]
fn requests_stand_on_rows_that_nothing_else_needs() {
    let mut home = sample::busy();
    let first = home.needs[0].clone();
    let needs = (0..7).map(|n| Need {
        id: format!("n{n}"),
        from: format!("Request {n}"),
        ..first.clone()
    });
    home.needs = needs.collect();
    let mut screen = on_a_day(home, 219, 60);
    press(&mut screen, Code::Down, 1_000);
    let words = text(&mut screen);
    for n in 0..7 {
        assert!(words.contains(&format!("Request {n}")), "{words}");
    }
}

// [screen.rows]
#[test]
fn the_heading_of_the_preview_stands_beside_that_of_the_prompt() {
    // The row and the form of its words, and the first row under it.
    let low = ((0, Form::Rule), 1);
    let tall = ((1, Form::Title), 3);
    for (cols, rows, (heading, under)) in [(219, 30, low), (315, 82, tall), (219, 60, tall)] {
        let mut home = sample::busy();
        home.needs[0].text = "./step\n".repeat(200);
        let mut screen = on_a_day(home, cols, rows);
        let seen = |screen: &mut Screen| {
            let side = |row: &&Row| row.region == Region::Side;
            let side: Vec<_> = screen.frame().rows.iter().filter(side).cloned().collect();
            let title = |spot: &Spot| {
                matches!(&spot.what, What::Words(text, Tone::Title)
                    if text.as_str() == "Rotate the signing keys")
            };
            let head = side.iter().find(|row| row.spots.iter().any(title));
            let first = side.iter().find(|row| row.form == Form::Row);
            let first = first.map(|row| (row.y, row.spots.clone())).unwrap();
            (head.map(|row| (row.y, row.form)), first)
        };
        let (head, first) = seen(&mut screen);
        assert_eq!((head, first.0), (Some(heading), under), "{cols}x{rows}");
        let col = screen.columns.side.unwrap().left;
        screen.input(
            Input::Wheel {
                by: 40,
                col,
                row: 0,
            },
            1_000,
        );
        let (head, later) = seen(&mut screen);
        assert_eq!((head, later.0), (Some(heading), under), "it stays");
        assert_ne!(later.1, first.1, "what is under it scrolls");
    }
}

// [queue.person-answers]
#[test]
fn a_spoken_answer_goes_out_by_itself_when_its_last_words_have_come() {
    let mut home = sample::busy();
    home.needs[0].reply = Reply::Text;
    let voice = Voice::pretend();
    let mut parts = parts();
    let queue = queue::Queue::default().with_voice(voice.clone(), true);
    parts[Which::Queue as usize] = Box::new(queue);
    let mut screen = Screen::new(parts, None, None);
    screen.clock(sample::NOW, 0);
    screen.resize(80, 40);
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
    for (n, code) in [Code::Down, Code::F2].into_iter().enumerate() {
        screen.prepare();
        screen.input(Input::Key(Key::plain(code)), 1_000 * (n as u64 + 1));
    }
    let hear = |screen: &mut Screen, lines: &[&str], ms| {
        lines.iter().for_each(|line| voice.say(line));
        screen.learned(ms);
        screen.frame();
    };
    hear(&mut screen, &[r#"{"is":"listening"}"#], 3_000);
    assert!(screen.restart_at() > 3_000, "a restart would cut them off");
    // Nobody waits before Enter until their own words have stood there for a moment.
    hear(&mut screen, &[r#"{"is":"words","text":"Not"}"#], 3_800);
    let draft = r#"{"is":"draft","text":"before Monday"}"#;
    hear(&mut screen, &[draft], 3_950);
    let sent = press(&mut screen, Code::Enter, 4_000);
    assert!(answered(&sent).is_empty());
    assert_eq!(voice.now().state, State::Finishing);
    let last = [
        r#"{"is":"words","text":"before Monday."}"#,
        r#"{"is":"over"}"#,
    ];
    hear(&mut screen, &last, 4_300);
    let effects = screen.effects();
    let given = effects.iter().filter_map(|effect| match effect {
        Effect::Ask(_, HomeRequest::Answer { given, .. }) => Some(given),
        _ => None,
    });
    let text = Given::Text("Not before Monday.".into());
    assert_eq!(given.collect::<Vec<_>>(), [&text]);
    assert_eq!(screen.restart_at(), 0);
    // The next request has come by itself, so another Enter waits until somebody has seen it.
    let sent = press(&mut screen, Code::Enter, 4_400);
    assert!(answered(&sent).is_empty());
    let sent = press(&mut screen, Code::Enter, 4_900);
    assert_eq!(answered(&sent).len(), 1);
}

// [queue.show-all] [queue.unsure]
#[test]
fn four_hundred_lines_on_a_phone_are_read_before_they_are_answered() {
    let mut home = sample::busy();
    home.needs.truncate(1);
    home.needs[0].text = (0..400).map(|n| format!("rm part-{n}\n")).collect();
    let mut screen = on_a_day(home, 36, 20);
    press(&mut screen, Code::Down, 1_000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Allow once") && shown.contains("/400"),
        "{shown}"
    );
    let mut read = HashSet::new();
    // Enter shows all of it, and each Down after that goes on by a page.
    let sent = (3..200).find(|n| {
        let words = text(&mut screen);
        // Only the request counts. The session can repeat a clipped copy below it.
        let rows = &screen.frame().rows;
        for (y, line) in words.lines().enumerate() {
            if rows
                .iter()
                .any(|r| r.which == Which::Queue && usize::from(r.y) == y)
            {
                let parts = line
                    .split_whitespace()
                    .filter_map(|word| word.strip_prefix("part-"));
                read.extend(parts.map(str::to_owned));
            }
        }
        let code = if n % 2 == 0 { Code::Down } else { Code::Enter };
        !answered(&press(&mut screen, code, 1_000 * n)).is_empty()
    });
    assert!(sent.is_some(), "it never gets to the answers");
    assert_eq!(read, (0..400).map(|n| n.to_string()).collect());
}

// [screen.guard]
#[test]
fn two_requests_that_arrive_under_enter_wait_for_another_one() {
    for (cols, rows) in [(36, 20), (54, 24), (54, 40), (104, 39)] {
        let mut home = sample::busy();
        let mut others = home.clone();
        home.needs.truncate(1);
        let mut screen = on_a_day(home, cols, rows);
        press(&mut screen, Code::Down, 1_000);
        // Someone answers the first one in its pane, and the same message brings two more.
        others.needs = others.needs[1..3].to_vec();
        others.version += 1;
        let next = others.needs[0].id.clone();
        screen.daemon(all(others), 2_000);
        screen.frame();
        for ms in [2_010, 2_399] {
            let sent = press(&mut screen, Code::Enter, ms);
            assert_eq!(answered(&sent), [""; 0], "{cols}x{rows}");
        }
        let sent = press(&mut screen, Code::Enter, 2_900);
        assert_eq!(answered(&sent), [next.as_str()], "{cols}x{rows}");
    }
}

// [screen.rows]
#[test]
fn what_stands_below_the_last_request_moves_up_once_after_the_answer() {
    for (cols, rows) in [(40, 24), (54, 24), (54, 40), (104, 39)] {
        let mut home = sample::busy();
        home.needs.truncate(1);
        let mut screen = on_a_day(home, cols, rows);
        let below = |screen: &mut Screen| {
            let rows = screen.frame().rows.iter().filter(|row| {
                row.region != Region::Side && !matches!(row.which, Which::Prompt | Which::Queue)
            });
            rows.map(|row| (row.y, row.key.clone())).collect::<Vec<_>>()
        };
        press(&mut screen, Code::Down, 1_000);
        let before = below(&mut screen);
        let sent = press(&mut screen, Code::Enter, 2_000);
        assert_eq!(answered(&sent).len(), 1, "{cols}x{rows}");
        let cleared = text(&mut screen)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(cleared.contains("✓ All clear"), "{cols}x{rows}\n{cleared}");
        assert_eq!(
            screen.focus,
            Which::Prompt,
            "nothing there is for the keyboard"
        );
        assert_eq!(below(&mut screen), before, "{cols}x{rows}");
        screen.clock(sample::NOW + 2, 0);
        assert!(!text(&mut screen).contains("All clear"), "{cols}x{rows}");
        assert!(below(&mut screen)[0].0 <= before[0].0, "{cols}x{rows}");
    }
}

// [sessions.count] [sessions.open] [screen.tap]
#[test]
fn a_status_change_moves_the_highlight_and_guards_the_old_position() {
    for (cols, search) in [40, 60, 80, 92, 164, 240]
        .into_iter()
        .flat_map(|cols| [(cols, false), (cols, true)])
    {
        let mut home = sample::busy();
        home.sessions.truncate(3);
        home.needs.clear();
        home.recently_closed = 0;
        let mut screen = on_a_day(home.clone(), cols, 40);
        if search {
            screen.input(
                Input::Key(Key {
                    ctrl: true,
                    ..Key::plain(Code::Char('f'))
                }),
                1_000,
            );
        } else {
            let key = if cols >= 92 { Code::Right } else { Code::Down };
            press(&mut screen, key, 1_000);
        }
        let position = |screen: &mut Screen, id: &str| {
            let frame = screen.frame();
            let row = frame
                .rows
                .iter()
                .find(|r| r.which == Which::Sessions && r.region != Region::Side && r.key == id)
                .unwrap();
            (row.margins.left + 4, row.y)
        };
        let (col, row) = position(&mut screen, "s1");
        home.sessions[1].state = SessionState::Done;
        home.version += 1;
        screen.daemon(all(home), 2_000);
        assert_eq!(position(&mut screen, "s2"), (col, row), "{cols}");
        assert_ne!(position(&mut screen, "s1"), (col, row), "{cols}");
        screen.input(Input::Tap { col, row }, 2_001);
        assert_eq!(screen.reading_session(), None, "{cols}");
        press(&mut screen, Code::Enter, 3_000);
        assert_eq!(screen.reading_session(), Some("s1"), "{cols}");
    }
}

// [screen.tap]
#[test]
fn a_tap_counts_although_a_new_second_moves_its_row_away() {
    let mut home = sample::busy();
    home.needs.truncate(1);
    let mut screen = on_a_day(home, 54, 40);
    press(&mut screen, Code::Down, 1_000);
    press(&mut screen, Code::Enter, 2_000);
    let session = |screen: &mut Screen| {
        // Aim at the last line so the next session moves into its place.
        let rows = screen.frame().rows.iter().rev();
        let mut rows = rows.filter(|row| row.which == Which::Sessions && row.key == "s1");
        rows.next().map(|row| (row.margins.left + 4, row.y))
    };
    assert!(text(&mut screen).contains("✓ All clear"));
    let (col, row) = session(&mut screen).unwrap();
    screen.clock(sample::NOW + 2, 0);
    screen.input(Input::Tap { col, row }, 4_000);
    screen.frame();
    assert_eq!(screen.reading_session(), Some("s1"));
    // A second click must not act on the newly pinned controls.
    screen.input(Input::Tap { col, row }, 4_150);
    assert_eq!(screen.reading_session(), Some("s1"));
    press(&mut screen, Code::Esc, 4_600);
    assert!(session(&mut screen).unwrap().1 < row, "it has moved by now");
    screen.input(Input::Tap { col, row }, 5_500);
    assert!(screen.reading_session().is_some_and(|other| other != "s1"));
}

/// The requests of a tap, and where the highlight stands after it.
fn tapped(screen: &mut Screen, (col, row): (u16, u16), arrived: u64) -> (Vec<String>, String) {
    screen.effects();
    screen.input_at(Input::Tap { col, row }, 5_020, arrived);
    let asked = screen
        .effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Ask(_, HomeRequest::Show { .. } | HomeRequest::Look { .. }) => None,
            Effect::Ask(_, request) => Some(format!("{request:?}")),
            _ => None,
        });
    let mut asked: Vec<_> = asked.collect();
    if let Some(id) = screen.reading_session() {
        asked.push(format!("Details {id}"));
    }
    let frame = screen.frame();
    let at = frame.target().map(|at| frame.rows[at].item());
    // Folding leaves the highlight alone. It may follow a request that moved.
    let target = format!("{at:?}");
    let folds = screen.folds;
    if folds.contains(&true) {
        return (asked, format!("{folds:?}"));
    }
    (asked, target)
}

// [screen.tap] [screen.guard]
#[test]
fn a_tap_is_about_what_stood_there_when_the_rows_move_in_that_moment() {
    let busy = sample::busy();
    let (mut fewer, mut more) = (busy.clone(), busy.clone());
    fewer.needs.remove(0);
    let new = Need {
        id: "new".into(),
        from: "Water the plants".into(),
        ..busy.needs[0].clone()
    };
    more.needs.insert(0, new);
    let (mut opened, mut moved, mut gone) = (0, 0, 0);
    // The last row is about the prompt, a request, or a session.
    for (cols, rows, down) in [(54, 60, 0), (156, 82, 1), (219, 60, 0), (99, 60, 6)] {
        let day = || {
            let mut screen = on_a_day(busy.clone(), cols, rows);
            for _ in 0..down {
                press(&mut screen, Code::Down, 1_000);
            }
            screen.frame();
            screen
        };
        let seen = day().frame().clone();
        // A few cells for each thing that a tap can do.
        let mut places: Vec<(&Row, &Tap, (u16, u16))> = Vec::new();
        for row in &seen.rows {
            for spot in &row.spots {
                let Some(tap) = spot.tap.as_ref().or(row.tap.as_ref()) else {
                    continue;
                };
                let does = |tap: &Tap| tap.0.split(' ').next().map(str::to_owned);
                let alike = places.iter().filter(|(other, t, _)| {
                    (other.region, other.which) == (row.region, row.which) && does(t) == does(tap)
                });
                let known = places
                    .iter()
                    .any(|(r, t, _)| r.item() == row.item() && *t == tap);
                if alike.count() < 3 && !known {
                    places.push((row, tap, (spot.x, row.y)));
                }
            }
        }
        for (row, tap, at) in places {
            let (asked, stands) = tapped(&mut day(), at, 5_000);
            // The rows move in the same moment, or the terminal gets them while the tap waits.
            for (home, drawn) in [(&fewer, false), (&more, true)] {
                let mut screen = day();
                screen.daemon(all(home.clone()), 5_010);
                let after = screen.prepare().rows.iter().find(|r| {
                    let mut taps = r.spots.iter().map(|s| &s.tap).chain([&r.tap]);
                    r.item() == row.item() && taps.any(|t| t.as_ref() == Some(tap))
                });
                let after = after.map(|row| row.y);
                if drawn {
                    screen.shown(5_015);
                }
                let now = tapped(&mut screen, at, 5_000);
                let what = format!("{cols}x{rows} {:?} {tap:?}", row.item());
                if after.is_none() {
                    assert_eq!(now.0, Vec::<String>::new(), "{what}");
                    gone += usize::from(!asked.is_empty());
                } else if row.which == Which::Queue {
                    // A request with other words needs another look.
                    assert!(now.0.is_empty() || now.0 == asked, "{what}: {now:?}");
                } else {
                    assert_eq!(now, (asked.clone(), stands.clone()), "{what}");
                    opened += usize::from(!asked.is_empty());
                    moved += usize::from(!asked.is_empty() && after != Some(at.1));
                }
            }
        }
    }
    assert!(
        opened > 5 && moved > 1 && gone > 0,
        "{opened} {moved} {gone}"
    );
}

// [screen.tap] [screen.letters]
#[test]
fn tapping_either_line_of_the_stopped_paste_notice_restores_enter() {
    for cols in [40, 60, 80] {
        for word in ["The paste", "it."] {
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(cols, 20);
            screen.daemon(
                FromDaemon::Event(HomeEvent::All(Box::new(sample::quiet()))),
                0,
            );
            screen.input(Input::PasteStopped("draft".into()), 10_000);
            let row = screen
                .frame()
                .rows
                .iter()
                .find(|row| {
                    row.spots.iter().any(
                        |spot| matches!(&spot.what, What::Words(text, _) if text.as_str().contains(word)),
                    )
                })
                .expect("the notice appears before another key");
            let tap = Input::Tap {
                col: row.start,
                row: row.y,
            };
            screen.input(tap, 11_000);
            assert!(
                !screen
                    .effects()
                    .iter()
                    .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Start { .. })))
            );
            screen.input(Input::Key(Key::plain(Code::Enter)), 11_001);
            let sent = screen.effects();
            assert!(
                sent.iter().any(|effect| matches!(
                    effect,
                    Effect::Ask(_, HomeRequest::Start { prompt, .. }) if prompt == "draft"
                )),
                "{sent:?}"
            );
        }
    }
}

// The rest of the paste can come just before the tap that the line asked for.
// [screen.tap] [prompt.choice]
#[test]
fn a_late_tap_on_the_stopped_paste_notice_changes_nothing() {
    for cols in [40, 60, 80] {
        let stopped = || {
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(cols, 20);
            let all = HomeEvent::All(Box::new(sample::quiet()));
            screen.daemon(FromDaemon::Event(all), 0);
            screen.input(Input::PasteStopped("draft".into()), 10_000);
            screen.frame();
            screen
        };
        // A tap elsewhere still positions the cursor.
        let mut screen = stopped();
        screen.input(Input::PasteEnd, 11_000);
        let prompt = screen
            .frame()
            .rows
            .iter()
            .find(|r| r.key == "prompt")
            .unwrap();
        let tap = Input::Tap {
            col: prompt.start,
            row: prompt.y,
        };
        screen.input(tap, 11_050);
        assert!(!screen.frame().rows.iter().any(|r| r.key == END_PASTE));
        assert_eq!(screen.saved_parts()["prompt"]["field"]["at"], 0);

        let mut cells = Vec::new();
        for row in stopped().frame.rows.iter().filter(|r| r.key == END_PASTE) {
            for spot in &row.spots {
                cells.extend((spot.x..spot.x + spot.width).map(|col| (col, row.y)));
            }
        }
        assert!(!cells.is_empty());
        for (col, row) in cells {
            for extra_line in [false, true] {
                let mut screen = stopped();
                // A line break and the marker can come in the same read. The
                // finger is still aiming at the previous frame.
                if extra_line {
                    let enter = Input::Key(Key::plain(Code::Enter));
                    screen.input_at(enter, 11_000, 11_000);
                }
                screen.input(Input::PasteEnd, 11_000);
                let before = screen.saved_parts();
                let text = Canvas::new(screen.frame(), 20, &Theme::default())
                    .grid
                    .text();
                assert!(text.contains("The rest of the paste arrived."), "{text}");
                screen.input(Input::Tap { col, row }, 11_050);
                assert!(!screen.frame().rows.iter().any(|r| r.key == END_PASTE));
                assert!(!screen.board, "{cols} columns, cell {col} opens the board");
                assert_eq!(screen.saved_parts(), before, "{cols} columns, cell {col}");
            }
        }
    }
}

// [screen.letters] [screen.tap]
#[test]
fn a_refusal_waits_until_the_paste_notice_has_left_the_screen() {
    let key = |code| Input::Key(Key::plain(code));
    let text = |screen: &mut Screen| {
        Canvas::new(screen.frame(), 20, &Theme::default())
            .grid
            .text()
    };
    let reason = "That request is gone.";
    for cols in [40, 60, 80] {
        for late in [false, true] {
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(cols, 20);
            let all = HomeEvent::All(Box::new(sample::quiet()));
            screen.daemon(FromDaemon::Event(all), 0);
            screen.ask(Which::Queue, HomeRequest::Later { need: "a".into() });
            let Some(Effect::Ask(number, _)) = screen.effects().pop() else {
                panic!();
            };
            screen.input(Input::PasteStopped("draft".into()), 10_000);
            if late {
                screen.input(Input::PasteEnd, 11_000);
            }
            let refused = HomeReply::Refused {
                why: Refusal::Gone,
                say: reason.into(),
            };
            screen.daemon(FromDaemon::Reply(number, refused), 12_000);
            assert!(!text(&mut screen).contains(reason));
            // The next letter either dismisses the confirmation or belongs to the paste.
            screen.input_at(key(Code::Char('a')), 15_000, 15_000);
            if !late {
                let row = screen
                    .frame()
                    .rows
                    .iter()
                    .find(|r| r.key == END_PASTE)
                    .unwrap();
                let tap = Input::Tap {
                    col: row.start,
                    row: row.y,
                };
                screen.input_at(tap, 16_000, 16_000);
            }
            // More input can arrive before the terminal takes the first frame with the reply.
            screen.input_at(key(Code::Char('b')), 18_000, 18_000);
            screen.prepare();
            screen.shown(20_000);
            screen.input(key(Code::Char('c')), 20_000 + READ - 1);
            let shown = text(&mut screen);
            assert!(
                shown.contains(reason) && shown.contains("draftabc"),
                "{shown}"
            );
            screen.input(key(Code::Char('d')), 20_000 + READ);
            assert!(!text(&mut screen).contains(reason));
        }
    }
}

// [screen.letters] [queue.person-answers]
#[test]
fn a_late_escape_only_dismisses_the_notice_above_a_finished_answer() {
    let mut screen = Screen::new(parts(), None, None);
    screen.clock(sample::NOW, 0);
    let mut home = sample::busy();
    home.needs.retain(|need| need.reply == Reply::Text);
    let all = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
    screen.daemon(all(home.clone()), 0);
    let key = |code| Input::Key(Key::plain(code));
    screen.input(key(Code::Down), 1_000);
    screen.input(Input::PasteStopped("first".into()), 12_000);
    screen.frame();
    home.needs.clear();
    screen.daemon(all(home), 13_000);
    screen.input(Input::PasteEnd, 14_000);
    screen.input(Input::Focus(true), 14_100);
    screen.input(Input::Point { col: 0, row: 0 }, 14_200);
    let text = |screen: &mut Screen| {
        Canvas::new(screen.frame(), 24, &Theme::default())
            .grid
            .text()
    };
    assert!(text(&mut screen).contains("The rest of the paste arrived."));
    screen.input(key(Code::Esc), 16_000);
    let kept = text(&mut screen);
    assert!(!kept.contains("paste arrived"));
    assert!(
        kept.contains("first") && kept.contains("Esc closes this."),
        "{kept}"
    );
    screen.input(key(Code::Esc), 17_000);
    assert!(!text(&mut screen).contains("Esc closes this."));
}

// [screen.tap] [screen.guard]
#[test]
fn tapping_the_request_count_closes_the_list_like_esc_and_highlights_the_request() {
    let key = |code| Input::Key(Key::plain(code));
    let find = Input::Key(Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    });
    for cols in [40, 60, 80] {
        let mut home = sample::many(40);
        // Keep enough matches to cover the queue. Make the first session the
        // best match so moving up doesn't also scroll through other projects.
        home.sessions[1].title = "Test the signing keys".into();
        home.sessions[1].updated = sample::NOW;
        let mut needs = std::mem::take(&mut home.needs);
        needs.truncate(1);
        let feed = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.resize(cols, 20);
        screen.daemon(feed(home.clone()), 0);
        screen.input(find.clone(), 1_000);
        screen.input(Input::Paste("test".into()), 1_100);
        screen.frame();
        home.needs = needs;
        home.version += 1;
        screen.daemon(feed(home), 2_000);
        let mut rows = screen.frame().rows.iter();
        let foot = rows
            .find(|row| row.tap.as_ref().is_some_and(|tap| tap.0 == HIDDEN_COUNT))
            .unwrap();
        let count = foot.spots.iter().find(|spot| {
            matches!(&spot.what, What::Words(text, _) if text.as_str().trim() == "1 needs you")
        }).unwrap();
        let tap = Input::Tap {
            col: count.x + 1,
            row: foot.y,
        };
        screen.input(tap.clone(), 2_399);
        assert_eq!(screen.focus, Which::Sessions);
        screen.input(tap, 3_000);
        let after = screen.frame().clone();
        assert_eq!(after.rows[after.target().unwrap()].which, Which::Queue);
        assert!(!screen.parts[Which::Sessions as usize].open());
        assert!(!screen.effects().iter().any(|effect| matches!(
            effect,
            Effect::Ask(_, HomeRequest::Answer { .. } | HomeRequest::Open { .. })
        )));

        // The same rows, including the gaps, as closing the list and moving up.
        screen.input(find.clone(), 4_000);
        screen.input(key(Code::Esc), 5_000);
        screen.frame();
        screen.input(key(Code::Up), 6_000);
        assert_eq!(screen.focus, Which::Queue, "{cols} columns");
        assert_eq!(&after, screen.frame(), "{cols} columns");
    }
}

#[test]
fn the_models_to_choose_from_start_at_the_first_one() {
    let mut screen = Screen::new(parts(), None, None);
    screen.clock(sample::NOW, 3_600);
    screen.resize(60, 14);
    let home = HomeEvent::All(Box::new(sample::busy()));
    screen.daemon(FromDaemon::Event(home), 0);
    let find = Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    };
    screen.input(Input::Key(find), 1_000);
    // The wheel leaves the list somewhere.
    screen.input(
        Input::Wheel {
            by: 4,
            col: 4,
            row: 0,
        },
        2_000,
    );
    let text = |screen: &mut Screen| {
        let grid = Canvas::new(screen.frame(), 14, &Theme::default()).grid;
        grid.text()
    };
    let before = text(&mut screen);
    assert_eq!(screen.scroll.offset, 4);
    let head = before
        .lines()
        .position(|row| row.contains("Opus 5.6 · max"));
    let row = head.unwrap() as u16;
    screen.input(Input::Tap { col: 4, row }, 3_000);
    let after = text(&mut screen);
    let mut rows = after.lines().filter(|row| !row.trim().is_empty());
    assert_eq!(screen.scroll.offset, 0, "{after}");
    assert!(rows.any(|row| row.contains("MODELS")), "{after}");
    let hint = rows.next().unwrap();
    assert!(hint.contains("vapor connections add"), "{after}");
    let first = rows.next().unwrap();
    assert!(
        first.contains("Claude") && first.contains("Fable"),
        "{after}"
    );
}

// [sessions.count] [sessions.reopen]
#[test]
fn the_last_closed_session_returns_to_the_prompt_without_sending() {
    for cols in [60, 240] {
        let mut home = sample::busy();
        let session = home.sessions.remove(13);
        home.sessions.clear();
        home.needs.clear();
        home.missions.clear();
        home.recently_closed = 1;
        let choice = home.choices.default.clone();
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.resize(cols, 30);
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        screen.frame();
        assert!(screen.shows(Which::Sessions));
        assert!(
            !screen
                .effects()
                .iter()
                .any(|effect| matches!(effect, Effect::Ask(_, HomeRequest::FindClosed { .. })))
        );
        screen.move_to(Which::Sessions);
        screen.stale = true;
        screen.frame();
        let enter = || Input::Key(Key::plain(Code::Enter));
        screen.input(enter(), 1000);
        screen.frame();
        let asked = screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(n, HomeRequest::FindClosed { .. }) => Some(n),
                _ => None,
            })
            .expect("Enter on the count asks for Closed");
        let found = HomeReply::Found {
            sessions: vec![session],
            chapters: vec![],
        };
        screen.daemon(FromDaemon::Reply(asked, found), 1500);
        screen.frame();
        screen.input(enter(), 2500);
        let opened = screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(n, HomeRequest::Open { .. }) => Some(n),
                _ => None,
            })
            .expect("Enter on the closed session asks to open it");
        let draft = HomeReply::Draft {
            prompt: "Check the build".into(),
            choice,
        };
        screen.daemon(FromDaemon::Reply(opened, draft), 3500);
        screen.frame();
        assert_eq!(screen.focus, Which::Prompt);
        screen.input(enter(), 3501);
        assert!(
            !screen
                .effects()
                .iter()
                .any(|effect| matches!(effect, Effect::Started))
        );
        screen.input(enter(), 4500);
        assert!(screen.effects().iter().any(|effect| matches!(effect,
            Effect::Ask(_, HomeRequest::Start {prompt, from: Some(_), ..}) if prompt == "Check the build")));
    }
}

#[test]
fn a_command_leads_from_the_prompt_to_the_closed_sessions() {
    for (cols, rows) in [(40, 20), (54, 24), (80, 40), (240, 60)] {
        let mut screen = opened(sample::busy(), true, cols, rows);
        let mut ms = 1_000;
        for letter in "/resume".chars() {
            ms += 100;
            press(&mut screen, Code::Char(letter), ms);
        }
        assert!(text(&mut screen).contains("/ COMMANDS"), "{cols}");
        let asked = press(&mut screen, Code::Enter, 3_000);
        let closed =
            |effect: &Effect| matches!(effect, Effect::Ask(_, HomeRequest::FindClosed { .. }));
        assert!(asked.iter().any(closed), "{cols}: {asked:?}");
        assert_eq!((screen.focus, draft(&screen)), (Which::Sessions, "".into()));
        assert!(text(&mut screen).contains("Closed"), "{cols}");
        for ms in [4_000, 5_000] {
            press(&mut screen, Code::Esc, ms);
        }
        assert_eq!(screen.focus, Which::Prompt, "{cols}");
    }
}

// [screen.rows] [screen.tap] [screen.guard]
#[test]
fn bottom_tabs_change_the_list_without_opening_a_pane_or_sending_the_draft() {
    let mut screen = on_a_day(sample::busy(), 40, 30);
    screen.input(Input::Paste("Unsent work".into()), 500);
    for (ms, col, which, name) in [
        (1_000, 19, Which::Missions, "MISSIONS"),
        (2_000, 39, Which::Usage, "USAGE"),
        (3_000, 0, Which::Sessions, "SESSIONS"),
    ] {
        let before = text(&mut screen);
        let tabs = before.lines().last().unwrap();
        assert!(
            ["Sessions", "Missions", "Usage"]
                .iter()
                .all(|n| tabs.contains(n)),
            "{before}"
        );
        screen.input(Input::Tap { col, row: 29 }, ms);
        let after = text(&mut screen);
        assert_eq!(screen.focus, which, "{after}");
        assert!(after.contains(name), "{after}");
        assert_eq!(draft(&screen), "Unsent work");
        assert!(!screen.effects().iter().any(|e| matches!(
            e,
            Effect::Ask(
                _,
                HomeRequest::Open { .. } | HomeRequest::Answer { .. } | HomeRequest::Start { .. }
            )
        )));
        for other in [Which::Sessions, Which::Missions, Which::Usage] {
            let visible = screen
                .frame()
                .rows
                .iter()
                .any(|r| r.which == other && r.form == Form::Rule);
            assert_eq!(visible, other == which, "{after}");
        }
    }
    screen.resize(60, 30);
    let wide = text(&mut screen);
    for name in ["SESSIONS", "MISSIONS", "USAGE"] {
        assert!(wide.contains(name), "{wide}");
    }
    assert!(!wide.lines().last().unwrap().contains("Sessions"));
}

// [screen.guard] [screen.tap] [screen.rows]
#[test]
fn tabs_cover_the_bottom_edge_and_a_resize_restarts_the_wait() {
    for (cols, rows, height) in [(27, 12, 1), (30, 18, 2), (40, 24, 2), (50, 30, 2)] {
        let mut screen = on_a_day(sample::busy(), cols, rows);
        for row in rows - height..rows {
            for col in 0..cols {
                let hit = targets::hit(screen.frame(), col, row).unwrap();
                let which = if col < (cols + 3) / 3 {
                    Which::Sessions
                } else if col < 2 * ((cols + 3) / 3) {
                    Which::Missions
                } else {
                    Which::Usage
                };
                assert_eq!(
                    hit.tap.0, NAMES[which as usize],
                    "{cols}x{rows} ({col}, {row})"
                );
            }
        }
        let tap = Input::Tap {
            col: cols / 2,
            row: rows - height,
        };
        screen.input(tap.clone(), 399);
        assert_eq!(screen.focus, Which::Prompt);
        screen.input(tap, 1000);
        assert_eq!(screen.focus, Which::Missions);
        screen.resize(cols, rows + 1);
        screen.frame();
        screen.input(Input::Tap { col: 0, row: rows }, 1200);
        assert_eq!(screen.focus, Which::Missions);
        screen.input(Input::Tap { col: 0, row: rows }, 2000);
        assert_eq!(screen.focus, Which::Sessions);
    }
}

// [screen.tap] [missions.list] [screen.rows]
#[test]
fn a_mission_can_be_read_and_found_again_without_opening_the_chat() {
    let mut screen = on_a_day(sample::busy(), 36, 24);
    screen.frame();
    screen.input(Input::Tap { col: 16, row: 23 }, 1000);
    columns::tap(&mut screen, "mission m1", 2000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("‹ Back") && shown.contains("Open chat"),
        "{shown}"
    );
    screen.input(Input::Tap { col: 0, row: 22 }, 3000);
    assert!(text(&mut screen).contains("SESSIONS"));
    screen.input(Input::Tap { col: 16, row: 22 }, 4000);
    assert!(text(&mut screen).contains("‹ Back"));
    assert_eq!(screen.inspected(), Some((Which::Missions, "m1".to_owned())));
    press(&mut screen, Code::Esc, 5000);
    assert_eq!(
        screen.highlighted(),
        Some((Which::Missions, "m1".to_owned()))
    );
    assert!(!screen.effects().iter().any(|e| matches!(
        e,
        Effect::Ask(_, HomeRequest::Open { .. } | HomeRequest::Answer { .. })
    )));
}

// [screen.rows] [screen.tap] [screen.guard]
#[test]
fn an_expanded_queue_stays_separate_from_the_list_on_a_phone() {
    for height in [24, 30] {
        let mut screen = on_a_day(sample::busy(), 40, height);
        screen.frame();
        screen.input(Input::Tap { col: 7, row: 2 }, 1_000);
        let queue = text(&mut screen);
        assert_eq!(screen.focus, Which::Queue, "{queue}");
        assert!(
            queue.contains("Allow once") && !queue.contains("MISSIONS") && !queue.contains("USAGE"),
            "{queue}"
        );
        screen.input(
            Input::Tap {
                col: 18,
                row: height - 1,
            },
            2_000,
        );
        let shown = text(&mut screen);
        assert_eq!(screen.focus, Which::Missions, "{shown}");
        assert!(
            shown.contains("MISSIONS")
                && !shown.contains("Allow once")
                && shown.contains("4 need you"),
            "{shown}"
        );
        screen.input(
            Input::Tap {
                col: 32,
                row: height - 4,
            },
            3_000,
        );
        let back = text(&mut screen);
        assert_eq!(screen.focus, Which::Queue, "{back}");
        assert!(back.contains("Allow once"), "{back}");
        assert!(answered(&screen.effects()).is_empty());
    }
}

// [screen.tap] [queue.person-answers]
#[test]
fn returning_through_the_count_keeps_an_answer_that_arrived_too_late() {
    let mut home = sample::many(40);
    home.needs.retain(|n| n.reply == Reply::Text);
    let mut screen = on_a_day(home.clone(), 40, 24);
    press(&mut screen, Code::Down, 1_000);
    screen.input(Input::Paste("keep this text".into()), 2_000);
    home.needs = sample::busy().needs;
    home.needs.retain(|n| n.reply != Reply::Text);
    home.version += 1;
    screen.daemon(all(home), 4_000);
    screen.settle(5_000);
    assert!(text(&mut screen).contains("keep this text"));

    screen.input(Input::Tap { col: 5, row: 23 }, 6_000);
    for n in 1..=12 {
        press(&mut screen, Code::Down, 6_000 + n * 1_000);
    }
    let hidden = text(&mut screen);
    assert!(
        hidden.contains("3 need you") && !hidden.contains("keep this text"),
        "{hidden}"
    );
    screen.input(Input::Tap { col: 32, row: 20 }, 20_000);
    let back = text(&mut screen);
    assert_eq!(screen.focus, Which::Queue);
    assert!(
        back.contains("keep this text") && back.contains("Esc closes this."),
        "{back}"
    );
    assert!(answered(&screen.effects()).is_empty());
}

// [sessions.open] [screen.tap]
#[test]
fn session_detail_opens_here_and_keeps_the_new_session_draft() {
    for cols in [40, 60, 80, 120, 240] {
        let mut home = sample::busy();
        home.needs.clear();
        let mut screen = opened(home, true, cols, 40);
        screen.input(Input::Paste("New work".into()), 1000);
        let row = screen
            .frame()
            .rows
            .iter()
            .find(|r| {
                r.tap.as_ref().is_some_and(|tap| tap.0.starts_with("open "))
                    && r.which == Which::Sessions
            })
            .unwrap();
        let tap = Input::Tap {
            col: row.margins.left + 4,
            row: row.y,
        };
        screen.input(tap, 2000);
        assert!(
            !screen
                .effects()
                .iter()
                .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Open { .. }))),
            "{cols}"
        );
        let shown = text(&mut screen);
        assert!(
            shown.contains("Rex") && shown.contains("Reply"),
            "{cols}\n{shown}"
        );
        screen.input(Input::Paste("Continue this work".into()), 3000);
        assert!(text(&mut screen).contains("Continue this work"));
        press(&mut screen, Code::Esc, 4000);
        assert_eq!(draft(&screen), "New work");
    }
}

mod columns;
mod inbox;
mod links;
pub(super) mod questions;
mod reading;
mod replies;
mod selection;
mod updates;

// [sessions.open] When the last tile disappears, focus stays on the reader
// until Escape, including across a resize to a single column.
#[test]
fn session_detail_keeps_the_highlight_when_the_last_tile_disappears() {
    let here = Here {
        clients: vec![Client::Claude, Client::Codex, Client::Antigravity]
            .into_iter()
            .map(|client| (client, Found::NotInstalled))
            .collect(),
        ..computer(false)
    };
    let first = Day {
        home: 0,
        words: vec![(5, 1), (5, 15), (1, 5)],
        counts: [2, 3, 4, 2],
    };
    let empty = Day {
        home: 1,
        words: vec![],
        counts: [0; 4],
    };
    let acts = vec![
        Act::Wait(400),
        Act::Tap(0, 15),
        Act::Day(empty),
        Act::Wait(400),
        Act::Resize(20, 8),
        Act::Key(Key::plain(Code::Esc)),
    ];
    walk(1, Just((here, first, acts, false)));
}

// [screen.tap]
#[test]
fn clicking_empty_space_below_the_prompt_focuses_the_input() {
    let below_prompt = |screen: &mut Screen| {
        let high = screen.high();
        let frame = screen.frame();
        let blank = |y| {
            !frame.rows.iter().any(|r| {
                r.y == y
                    && r.margins.from == 0
                    && (!r.spots.is_empty() || r.tap.is_some() || r.form != Form::Row)
            })
        };
        (2..high)
            .find(|y| blank(y - 1) && blank(*y))
            .map(|y| (4, y))
    };

    // The gap is below the cards in a single column and above Usage
    // when the grids have a separate column.
    for (cols, rows) in [(60, 40), (80, 40), (120, 40), (240, 40)] {
        let mut home = sample::busy();
        home.needs.clear();
        home.sessions.clear();
        home.recently_closed = 0;
        let mut screen = opened(home, true, cols, rows);
        screen.frame();
        // Move focus away from the prompt.
        let away = if cols >= 92 { Code::Right } else { Code::Down };
        press(&mut screen, away, 1_000);
        assert_eq!(screen.focus, Which::Missions, "{cols}x{rows}");

        let (col, row) = below_prompt(&mut screen)
            .unwrap_or_else(|| panic!("expected empty space below prompt at {cols}x{rows}"));
        screen.input(Input::Tap { col, row }, 2_000);
        assert_eq!(screen.focus, Which::Prompt, "blank space at {cols}x{rows}");
        screen.input(Input::Key(Key::plain(Code::Char('a'))), 2_100);
        assert_eq!(draft(&screen), "a");

        // Move focus to Missions again and click non-button space on the prompt CHOICE row.
        screen.move_to(Which::Missions);
        screen.frame();
        assert_eq!(screen.focus, Which::Missions);
        let choice_row = screen
            .frame()
            .rows
            .iter()
            .find(|r| r.region == Region::Main && r.which == Which::Prompt && r.key == CHOICE)
            .cloned();
        if let Some(choice) = choice_row {
            // Find a cell on the CHOICE row that is not on any clickable spot.
            let empty_col = (choice.margins.left..choice.margins.left + choice.margins.width)
                .find(|&c| targets::hit(screen.frame(), c, choice.y).is_none());
            if let Some(c) = empty_col {
                screen.input(
                    Input::Tap {
                        col: c,
                        row: choice.y,
                    },
                    4_000,
                );
                assert_eq!(screen.focus, Which::Prompt, "choice gap at {cols}x{rows}");
            }
        }

        // Clicking empty space below a draft with cursor at start moves cursor to the end.
        screen.input(Input::Paste("bc".into()), 4_200);
        press(&mut screen, Code::Home, 4_300);
        let (col, row) = below_prompt(&mut screen).unwrap();
        screen.input(Input::Tap { col, row }, 4_500);
        screen.input(Input::Key(Key::plain(Code::Char('z'))), 4_600);
        assert_eq!(
            draft(&screen),
            "abcz",
            "cursor moved to end at {cols}x{rows}"
        );

        // Clicking empty space below an open Models picker closes Models and focuses Prompt.
        press(&mut screen, Code::Tab, 5_000);
        assert!(
            screen.board,
            "models opened at {cols}x{rows}\n{}",
            text(&mut screen)
        );
        let high = screen.high();
        let prompt_end = screen
            .frame()
            .rows
            .iter()
            .filter(|r| {
                r.region == Region::Main
                    && r.y < high
                    && r.which == Which::Prompt
                    && (!r.spots.is_empty() || r.tap.is_some() || r.form != Form::Row)
            })
            .map(|r| r.y)
            .max()
            .unwrap();
        let below_models = screen
            .frame()
            .rows
            .iter()
            .filter(|r| {
                r.region == Region::Main
                    && r.y < high
                    && r.y > prompt_end
                    && (!r.spots.is_empty() || r.tap.is_some() || r.form != Form::Row)
            })
            .map(|r| r.y)
            .min()
            .unwrap_or(high);
        if prompt_end + 1 < below_models {
            screen.input(
                Input::Tap {
                    col: 4,
                    row: prompt_end + 1,
                },
                5_500,
            );
            screen.frame();
            assert_eq!(screen.focus, Which::Prompt);
            assert!(
                !screen.board,
                "models closed at {cols}x{rows}\n{}",
                text(&mut screen)
            );
        } else {
            assert_eq!(
                cols, 240,
                "expected blank rows below models at {cols}x{rows}"
            );
            press(&mut screen, Code::Esc, 5_500);
        }

        // On wide panes with a preview column, clicking empty space in Region::Side keeps focus.
        if cols >= 120 {
            screen.move_to(Which::Missions);
            screen.frame();
            assert_eq!(screen.focus, Which::Missions);
            let side_col = screen
                .columns
                .side
                .unwrap_or_else(|| screen.columns.tiles.unwrap().0)
                .left
                + 2;
            screen.input(
                Input::Tap {
                    col: side_col,
                    row: rows - 5,
                },
                6_500,
            );
            assert_eq!(
                screen.focus,
                Which::Missions,
                "preview space shouldn't steal focus"
            );
        }
    }

    // Narrow tabbed mode (40x30): open Settings keeps focus on empty tap; empty Sessions hint
    // and empty space below a short Missions list focus Prompt.
    let mut home = sample::quiet();
    home.sessions.clear();
    home.recently_closed = 0;
    let mut screen = opened(home, true, 40, 30);
    screen.frame();
    screen.shown(0);
    screen.input(Input::Tap { col: 34, row: 29 }, 1_000);
    assert_eq!(screen.focus, Which::Usage);
    // Tapping empty space below Usage when Usage is open (Settings) must NOT close Settings.
    let settings = tap_words(screen.frame(), "Settings").unwrap();
    screen.shown(1_000);
    screen.input(settings, 1_500);
    screen.frame();
    screen.shown(1_500);
    assert_eq!(screen.focus, Which::Usage);
    assert_eq!(screen.open, Some(Which::Usage));
    screen.input(Input::Tap { col: 10, row: 24 }, 2_000);
    screen.frame();
    assert_eq!(
        screen.focus,
        Which::Usage,
        "Settings stays open on empty tap"
    );
    assert_eq!(screen.open, Some(Which::Usage));
    press(&mut screen, Code::Esc, 2_500);

    // Tap empty space below short Missions list in narrow mode -> focuses Prompt.
    let mut home = sample::busy();
    home.needs.clear();
    home.missions.truncate(1);
    let mut screen = opened(home, true, 40, 30);
    screen.frame();
    screen.shown(0);
    screen.input(Input::Tap { col: 18, row: 29 }, 1_000);
    assert_eq!(screen.focus, Which::Missions);
    screen.frame();
    screen.shown(1_000);
    screen.input(Input::Tap { col: 10, row: 20 }, 2_000);
    assert_eq!(
        screen.focus,
        Which::Prompt,
        "narrow empty canvas focuses Prompt"
    );
}

// [screen.tap] [screen.guard]
#[test]
fn clicking_empty_space_preserves_guards_and_focuses_other_open_inputs() {
    // 1. Folder picker: tapping the folder input places the cursor, and empty space below keeps it open.
    let mut home = sample::quiet();
    home.choices.folders = vec!["/Users/me/src/vapor".into()];
    let mut screen = opened(home, true, 80, 40);
    screen.frame();
    let folder_btn = tap_words(screen.frame(), "src/vapor").unwrap();
    screen.input(folder_btn, 1_000);
    screen.input(Input::Paste("vapor".into()), 1_100);
    let folder_row = screen
        .frame()
        .rows
        .iter()
        .find(|r| r.which == Which::Prompt && r.key == "folder")
        .unwrap()
        .clone();
    // Click on index 1 ('a' in "vapor") and type 'X' -> "vXapor".
    screen.input(
        Input::Tap {
            col: folder_row.start + 1,
            row: folder_row.y,
        },
        1_200,
    );
    screen.input(Input::Key(Key::plain(Code::Char('X'))), 1_300);
    assert!(
        text(&mut screen).contains("vXapor"),
        "{}",
        text(&mut screen)
    );
    // Click empty space below folder list -> keeps Folders open and moves cursor to end.
    screen.input(
        Input::Tap {
            col: 4,
            row: folder_row.y + 6,
        },
        1_400,
    );
    screen.input(Input::Key(Key::plain(Code::Char('!'))), 1_500);
    assert!(
        text(&mut screen).contains("vXapor!"),
        "{}",
        text(&mut screen)
    );

    // 2. Sessions search: clicking empty space below results focuses the search input at end.
    let mut home = sample::busy();
    home.needs.clear();
    home.sessions.truncate(1);
    for cols in [80, 240] {
        let mut screen = opened(home.clone(), true, cols, 40);
        screen.frame();
        screen.shown(0);
        screen.input(
            Input::Key(Key {
                ctrl: true,
                ..Key::plain(Code::Char('f'))
            }),
            1_000,
        );
        screen.input(Input::Paste("abc".into()), 1_100);
        press(&mut screen, Code::Home, 1_200);
        screen.shown(1_200);
        let tap_col = if cols >= 219 {
            screen.columns.tiles.unwrap().0.left + 4
        } else {
            4
        };
        screen.input(
            Input::Tap {
                col: tap_col,
                row: 25,
            },
            1_700,
        );
        assert_eq!(screen.focus, Which::Sessions, "search focus at {cols}");
        screen.input(Input::Key(Key::plain(Code::Char('Z'))), 1_800);
        assert!(
            text(&mut screen).contains("abcZ"),
            "search cursor at end at {cols}\n{}",
            text(&mut screen)
        );
    }

    // 3. Queue text input: clicking empty space below a settled text question focuses its answer
    // input, without ever sending an answer.
    let mut home = sample::quiet();
    home.needs = sample::busy()
        .needs
        .into_iter()
        .filter(|n| n.reply == Reply::Text)
        .take(1)
        .collect();
    let mut screen = opened(home, true, 80, 40);
    screen.frame();
    screen.shown(0);
    press(&mut screen, Code::Down, 1_000);
    assert_eq!(screen.focus, Which::Queue);
    screen.input(Input::Paste("ans".into()), 1_100);
    press(&mut screen, Code::Home, 1_200);
    screen.shown(1_200);
    // Find blank row directly below Queue and above Missions/Usage.
    let q_end = screen
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main
                && r.form != Form::Foot
                && r.which == Which::Queue
                && (!r.spots.is_empty() || r.tap.is_some())
        })
        .map(|r| r.y)
        .max()
        .unwrap();
    screen.effects();
    screen.input(
        Input::Tap {
            col: 4,
            row: q_end + 2,
        },
        1_700,
    );
    assert_eq!(screen.focus, Which::Queue);
    assert!(screen.effects().is_empty(), "must not send answer");
    screen.input(Input::Key(Key::plain(Code::Char('!'))), 1_800);
    assert!(text(&mut screen).contains("ans!"), "{}", text(&mut screen));

    // 3b. Clicking Usage's border rule (tall) or a 1-row separator between Missions and Usage
    // (short) does not steal focus from Missions.
    let mut home = sample::busy();
    home.needs.clear();
    home.sessions.clear();
    home.recently_closed = 0;
    let mut screen = opened(home.clone(), true, 80, 40);
    screen.frame();
    press(&mut screen, Code::Down, 1_000);
    assert_eq!(screen.focus, Which::Missions);
    let high = screen.high();
    let u_rule = screen
        .frame()
        .rows
        .iter()
        .find(|r| {
            r.region == Region::Main
                && r.y < high
                && r.which == Which::Usage
                && r.form == Form::Rule
        })
        .map(|r| r.y)
        .unwrap();
    screen.input(
        Input::Tap {
            col: 4,
            row: u_rule,
        },
        1_500,
    );
    assert_eq!(
        screen.focus,
        Which::Missions,
        "Usage border rule must not steal focus"
    );

    let mut short = opened(home, true, 80, 24);
    short.frame();
    press(&mut short, Code::Down, 1_000);
    assert_eq!(short.focus, Which::Missions);
    let high = short.high();
    let m_end = short
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Tiles
                && r.y < high
                && r.which == Which::Missions
                && (!r.spots.is_empty() || r.tap.is_some() || r.form != Form::Row)
        })
        .map(|r| r.y)
        .max()
        .unwrap();
    let u_start = short
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main
                && r.y < high
                && r.which == Which::Usage
                && (!r.spots.is_empty() || r.tap.is_some() || r.form != Form::Row)
        })
        .map(|r| r.y)
        .min()
        .unwrap();
    if u_start == m_end + 2 {
        short.input(
            Input::Tap {
                col: 4,
                row: m_end + 1,
            },
            1_500,
        );
        assert_eq!(
            short.focus,
            Which::Missions,
            "1-row separator must not steal focus"
        );
    }

    // 4. First-run setup: clicking empty space below Setup must not steal focus from Setup.
    let mut screen = opened(sample::defaults(), true, 80, 40);
    screen.frame();
    assert_eq!(screen.focus, Which::Setup);
    screen.input(Input::Tap { col: 4, row: 35 }, 1_000);
    assert_eq!(screen.focus, Which::Setup);

    // 5. Unseen permission arriving in empty space: a tap aimed at the empty space
    // focuses Prompt and never approves the unseen permission.
    let mut home = sample::busy();
    home.needs.clear();
    home.sessions.clear();
    home.missions.clear();
    home.recently_closed = 0;
    let mut screen = opened(home.clone(), true, 80, 40);
    screen.frame();
    screen.shown(0);
    press(&mut screen, Code::Down, 1_000);
    screen.shown(1_000);
    assert_eq!(screen.focus, Which::Usage);
    let high = screen.high();
    let empty_y = screen
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main
                && r.y < high
                && r.which == Which::Prompt
                && !r.spots.is_empty()
        })
        .map(|r| r.y)
        .max()
        .unwrap()
        + 3;
    // Daemon delivers a permission right where empty_y is, before the person sees it.
    let mut with_need = sample::busy();
    with_need.version = home.version + 1;
    screen.daemon(all(with_need), 2_000);
    screen.prepare();
    screen.effects();
    screen.input_at(
        Input::Tap {
            col: 4,
            row: empty_y,
        },
        2_050,
        2_010,
    );
    assert!(answered(&screen.effects()).is_empty());
    assert_eq!(screen.focus, Which::Prompt);

    // 6. Newly arrived Reply::Text question (< 400 ms) must not take focus or cursor on empty tap.
    let mut home = sample::quiet();
    home.needs.clear();
    let mut screen = opened(home.clone(), true, 80, 40);
    screen.frame();
    screen.shown(0);
    press(&mut screen, Code::Down, 1_000);
    screen.shown(1_000);
    let before_focus = screen.focus;
    assert_ne!(before_focus, Which::Queue);
    let mut arrived = home.clone();
    arrived.version += 1;
    arrived.needs = sample::busy()
        .needs
        .into_iter()
        .filter(|n| n.reply == Reply::Text)
        .take(1)
        .collect();
    screen.daemon(all(arrived), 1_900);
    screen.frame();
    screen.shown(1_900);
    let high = screen.high();
    let q_end = screen
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main
                && r.y < high
                && r.which == Which::Queue
                && (!r.spots.is_empty() || r.tap.is_some())
        })
        .map(|r| r.y)
        .max()
        .unwrap();
    // 100 ms after Queue arrived (< HOLD = 400 ms): must not move cursor into the new question.
    screen.input(
        Input::Tap {
            col: 4,
            row: q_end + 2,
        },
        2_000,
    );
    assert_eq!(
        screen.focus, before_focus,
        "unsettled Queue must not take focus on empty tap"
    );

    // 7. Unseen replacement of a Queue permission with a Reply::Text question must not focus Queue.
    let perm = sample::busy()
        .needs
        .into_iter()
        .find(|n| matches!(n.reply, Reply::One { .. }))
        .unwrap();
    let text_need = sample::busy()
        .needs
        .into_iter()
        .find(|n| n.reply == Reply::Text)
        .unwrap();
    let mut perm_home = sample::quiet();
    perm_home.needs = vec![perm];
    let mut screen = opened(perm_home.clone(), true, 80, 40);
    screen.frame();
    screen.shown(0);
    press(&mut screen, Code::Down, 1_000);
    screen.shown(1_000);
    assert_eq!(screen.focus, Which::Queue);
    let high = screen.high();
    let q_end = screen
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main
                && r.y < high
                && r.which == Which::Queue
                && (!r.spots.is_empty() || r.tap.is_some())
        })
        .map(|r| r.y)
        .max()
        .unwrap();
    let mut swapped = perm_home;
    swapped.version += 1;
    swapped.needs = vec![text_need.clone()];
    screen.daemon(all(swapped), 2_000);
    screen.prepare();
    // Tap arrived before the replacement frame was shown -> must not put cursor into new question.
    screen.input_at(
        Input::Tap {
            col: 4,
            row: q_end + 2,
        },
        2_050,
        2_010,
    );
    assert!(
        !screen
            .frame()
            .rows
            .iter()
            .any(|r| r.which == Which::Queue && r.cursor.is_some()),
        "unseen Queue replacement must not place cursor"
    );

    // 8. Interior non-button gaps and narrow thumb gaps inside Models must not dismiss Models.
    let mut screen = opened(sample::quiet(), true, 80, 40);
    screen.frame();
    screen.shown(0);
    press(&mut screen, Code::Tab, 1_000);
    screen.shown(1_000);
    assert!(screen.board);
    let high = screen.high();
    let list_y = screen
        .frame()
        .rows
        .iter()
        .find(|r| {
            r.region == Region::Main && r.y < high && r.which == Which::Prompt && r.key == LIST
        })
        .map(|r| r.y)
        .unwrap();
    // Click non-button gap on a Models body row (such as the usage column or Effort heading).
    let frame = screen.frame();
    let body_gap = frame
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main && r.y > list_y && r.y < high && r.which == Which::Prompt
        })
        .find_map(|r| {
            (r.margins.left..r.margins.left + r.margins.width)
                .find(|&c| targets::hit(frame, c, r.y).is_none())
                .map(|c| (c, r.y))
        })
        .expect("expected a non-button gap inside Models");
    screen.input(
        Input::Tap {
            col: body_gap.0,
            row: body_gap.1,
        },
        1_500,
    );
    screen.frame();
    assert!(
        screen.board,
        "clicking gap inside Models must keep Models open"
    );

    // Narrow pane (40x30): blank thumb rows between Models rows must not dismiss Models.
    let mut narrow = opened(sample::quiet(), true, 40, 30);
    narrow.frame();
    narrow.shown(0);
    press(&mut narrow, Code::Tab, 1_000);
    narrow.shown(1_000);
    assert!(narrow.board);
    let high = narrow.high();
    let list_y = narrow
        .frame()
        .rows
        .iter()
        .find(|r| {
            r.region == Region::Main && r.y < high && r.which == Which::Prompt && r.key == LIST
        })
        .map(|r| r.y)
        .unwrap();
    let last_prompt = narrow
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main
                && r.y > list_y
                && r.y < high
                && r.which == Which::Prompt
                && (!r.spots.is_empty() || r.tap.is_some() || r.form != Form::Row)
        })
        .map(|r| r.y)
        .max()
        .unwrap();
    let frame = narrow.frame();
    let narrow_gap = (list_y + 1..last_prompt).find_map(|y| {
        let row_blank = frame
            .at(4, y)
            .is_none_or(|i| frame.rows[i].spots.is_empty() && frame.rows[i].tap.is_none());
        if !row_blank {
            return None;
        }
        (4..36)
            .find(|&c| targets::hit(frame, c, y).is_none())
            .map(|c| (c, y))
    });
    if let Some((col, row)) = narrow_gap {
        narrow.input(Input::Tap { col, row }, 1_500);
        narrow.frame();
        assert!(
            narrow.board,
            "narrow thumb gap inside Models must keep Models open"
        );
    }

    // 9. Wide pane (240x40): returning from Sessions tiles via empty space below Queue preserves
    // Queue's open item (#1 Reply::Text) instead of resetting to item #0 (permission).
    let perm = sample::busy()
        .needs
        .into_iter()
        .find(|n| matches!(n.reply, Reply::One { .. }))
        .unwrap();
    let mut wide_home = sample::busy();
    wide_home.needs = vec![perm, text_need];
    wide_home.missions.clear();
    let mut wide = opened(wide_home, true, 240, 40);
    wide.frame();
    wide.shown(0);
    press(&mut wide, Code::Down, 1_000);
    assert_eq!(wide.focus, Which::Queue);
    // Select item #1 (Reply::Text), paste text, move cursor to start, then move to tiles.
    press(&mut wide, Code::Down, 1_100);
    wide.input(Input::Paste("reply".into()), 1_200);
    press(&mut wide, Code::Home, 1_300);
    wide.frame();
    assert!(text(&mut wide).contains("reply"));
    // Leave Queue to Sessions tiles (move_to preserves Queue's state in back).
    wide.move_to(Which::Sessions);
    assert_eq!(wide.focus, Which::Sessions);
    assert_eq!(wide.back, Some(Which::Queue));
    wide.frame();
    wide.shown(1_800);
    let high = wide.high();
    let q_end = wide
        .frame()
        .rows
        .iter()
        .filter(|r| {
            r.region == Region::Main
                && r.y < high
                && r.which == Which::Queue
                && (!r.spots.is_empty() || r.tap.is_some())
        })
        .map(|r| r.y)
        .max()
        .unwrap();
    wide.effects();
    wide.input(
        Input::Tap {
            col: 4,
            row: q_end + 2,
        },
        2_300,
    );
    assert_eq!(wide.focus, Which::Queue);
    assert!(
        wide.effects().is_empty(),
        "must not send or approve permission"
    );
    wide.input(Input::Key(Key::plain(Code::Char('!'))), 2_400);
    assert!(
        text(&mut wide).contains("reply!"),
        "must preserve Queue item #1 and move cursor to end:\n{}",
        text(&mut wide)
    );
}

// [screen.foot] [screen.tap] [screen.widths]
#[test]
fn home_footer_has_one_way_to_open_settings_with_or_without_the_login_rows() {
    use vapor_proto::home::WakeSupport;
    for (cols, rows) in [(156, 54), (80, 42), (60, 32), (40, 24)] {
        let mut home = sample::quiet();
        home.wake.support = WakeSupport::Display;
        let mut screen = opened(home, true, cols, rows);
        press(&mut screen, Code::Char('x'), 1_000);
        let shown = text(&mut screen);
        assert_eq!(shown.matches("Settings").count(), 1, "{cols}\n{shown}");
        assert!(shown.contains("F4 Settings"), "{cols}\n{shown}");
        let tap = tap_words(screen.frame(), "Settings").unwrap();
        screen.input(tap, 2_000);
        assert!(text(&mut screen).contains("Review setup"), "{cols}");
        press(&mut screen, Code::Esc, 3_000);
        press(&mut screen, Code::Esc, 4_000);
        press(&mut screen, Code::F4, 5_000);
        assert!(text(&mut screen).contains("Review setup"), "{cols}");
        assert_eq!(draft(&screen), "x");
    }
}

// [screen.foot] [screen.guard]
#[test]
fn moving_settings_to_the_footer_restarts_the_tap_guard() {
    let mut home = sample::quiet();
    let mut screen = opened(home.clone(), true, 156, 54);
    let full = text(&mut screen);
    assert!(full.contains("Add a login…    F4 Settings"), "{full}");
    screen.settle(1_000);
    screen.resize(80, 24);
    let small = text(&mut screen);
    assert!(!small.contains("Add a login"), "{small}");
    let tap = tap_words(screen.frame(), "F4 Settings").unwrap();
    screen.input(tap.clone(), 1_100);
    assert_eq!(screen.focus, Which::Prompt);
    screen.input(tap, 1_800);
    assert!(text(&mut screen).contains("Review setup"));
    home.version += 1;
    home.settings.rows.clear();
    screen.daemon(all(home), 2_500);
    screen.resize(156, 54);
    let shown = text(&mut screen);
    assert!(!shown.contains("Settings"), "{shown}");
    press(&mut screen, Code::F4, 3_200);
    assert!(!text(&mut screen).contains("Review setup"));
}

// [screen.foot] [prompt.choice] [prompt.models]
#[test]
fn home_footer_keeps_the_model_with_the_prompt_and_out_of_usage() {
    let mut screen = opened(sample::quiet(), true, 156, 54);
    for (ms, key) in [(1_000, Code::Tab), (2_000, Code::Down)] {
        press(&mut screen, key, ms);
    }
    let picker = text(&mut screen);
    assert!(picker.contains("gpt-6.3-astra persistent"), "{picker}");
    for (ms, key) in [(3_000, Code::Enter), (4_000, Code::Char('x'))] {
        press(&mut screen, key, ms);
        let shown = text(&mut screen);
        assert!(shown.contains("Astra 6.3 · persistent"), "{shown}");
        assert!(shown.contains("Add a login"), "{shown}");
        let last = shown.lines().last().unwrap().trim();
        assert!(last.ends_with("start"), "{last}");
        for repeated in ["astra", "persistent", "coa", "models", "effort"] {
            assert!(!last.contains(repeated), "{last}");
        }
    }
}

// [screen.foot] [settings.first-run] [settings.now]
#[test]
fn the_footer_reopens_setup_without_overwriting_the_prompt_or_settings() {
    for cols in [40, 60, 80, 120] {
        let mut screen = opened(sample::quiet(), true, cols, 32);
        press(&mut screen, Code::Char('x'), 1_000);
        screen.shown(1_000);
        let open = tap_words(screen.frame(), "Settings").expect("Settings on Home");
        screen.input(open, 1_900);
        screen.frame();
        screen.shown(1_900);
        let review = tap_words(screen.frame(), "Review setup").expect("Review from Settings");
        screen.input(review, 2_800);
        assert_eq!(screen.focus, Which::Setup);
        let shown = text(&mut screen);
        assert!(shown.contains("VAPOR DEFAULTS"), "{cols}\n{shown}");
        assert!(press(&mut screen, Code::Esc, 3_600).is_empty());
        assert_eq!(draft(&screen), "x");
        assert!(!screen.starting());
    }
}

fn tap_words(frame: &Frame, words: &str) -> Option<Input> {
    frame.rows.iter().find_map(|row| {
        let spot = row.spots.iter().find(
            |spot| matches!(&spot.what, What::Words(text, _) if text.as_str().contains(words)),
        )?;
        Some(Input::Tap {
            col: spot.x,
            row: row.y,
        })
    })
}

// [settings.first-run] [screen.foot]
#[test]
fn f4_opens_settings_and_r_reviews_setup_from_the_keyboard() {
    for cols in [40, 54, 80, 156] {
        let mut screen = opened(sample::quiet(), true, cols, 24);
        screen.frame();
        screen.shown(0);
        assert!(press(&mut screen, Code::F4, 1_000).is_empty());
        let shown = text(&mut screen);
        assert!(shown.contains("Review setup"), "{cols}\n{shown}");
        assert!(press(&mut screen, Code::Char('r'), 2_000).is_empty());
        assert_eq!(screen.focus, Which::Setup);
        assert!(screen.starting());
        press(&mut screen, Code::End, 3_000);
        let shown = text(&mut screen);
        assert!(
            shown.contains("Local question hints") && shown.contains("Keep these"),
            "{cols}\n{shown}"
        );
        assert!(press(&mut screen, Code::Esc, 4_000).is_empty());
        assert!(!screen.starting());
    }
}

// [settings.first-run] [settings.now] [screen.foot]
#[test]
fn connections_only_home_opens_settings_and_reviews_setup() {
    let mut home = sample::connections();
    home.settings = sample::quiet().settings;
    assert_eq!(home.usage.outlook, Outlook::NotSetUp);
    assert!(crate::picker::has_connections(&home));
    for cols in [40, 60, 80, 120] {
        let mut screen = opened(home.clone(), false, cols, 32);
        press(&mut screen, Code::Char('q'), 1_000);
        screen.frame();
        screen.shown(1_000);
        assert!(!screen.first_run());
        // Keyboard F4 opens Settings and survives a subsequent feed update.
        assert!(press(&mut screen, Code::F4, 1_900).is_empty());
        assert_eq!(screen.focus, Which::Usage);
        let shown = text(&mut screen);
        assert!(shown.contains("Review setup"), "{cols}\n{shown}");
        screen.daemon(
            FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))),
            2_100,
        );
        assert_eq!(screen.focus, Which::Usage);
        assert!(text(&mut screen).contains("Review setup"), "{cols}");
        // R opens Review setup, and Esc returns to the prompt without losing the draft.
        assert!(press(&mut screen, Code::Char('r'), 2_500).is_empty());
        assert_eq!(screen.focus, Which::Setup);
        assert!(screen.starting());
        let shown = text(&mut screen);
        assert!(shown.contains("VAPOR DEFAULTS"), "{cols}\n{shown}");
        assert!(press(&mut screen, Code::Esc, 3_000).is_empty());
        assert_eq!(screen.focus, Which::Prompt);
        assert_eq!(draft(&screen), "q");
        assert!(!screen.starting());
        // Clicking Settings in the footer opens Settings too.
        screen.frame();
        screen.shown(3_100);
        let open = tap_words(screen.frame(), "Settings").expect("Settings on connections Home");
        screen.input(open, 4_000);
        assert_eq!(screen.focus, Which::Usage);
        assert!(text(&mut screen).contains("Review setup"), "{cols}");
        assert!(press(&mut screen, Code::Esc, 4_500).is_empty());
        assert!(!text(&mut screen).contains("Review setup"), "{cols}");
        assert!(press(&mut screen, Code::Esc, 4_700).is_empty());
        assert_eq!(screen.focus, Which::Prompt);
        assert_eq!(draft(&screen), "q");
    }
}

// [settings.first-run] [screen.widths] [prompt.choice]
#[test]
fn first_run_offers_a_subscription_and_offline_setup_without_a_login() {
    for cols in [40, 60, 80, 120] {
        let mut screen = opened(sample::first_run(), false, cols, 12);
        let shown = text(&mut screen);
        for words in [
            "subscription",
            "Add Claude Code",
            "API or cloud",
            "no subscription",
            "vapor connections add",
            "vapor connections --help",
        ] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        press(&mut screen, Code::Up, 1_000);
        assert!(text(&mut screen).contains("setup"));
    }
}

// [prompt.choice] [screen.widths] [screen.tap]
#[test]
fn a_short_picker_keeps_the_destination_the_cost_warning_and_the_way_back_in_view() {
    for (cols, rows) in [(40, 12), (60, 12), (80, 12), (120, 24)] {
        for bound in [false, true] {
            let mut home = sample::connections();
            if bound {
                home.choices
                    .connection_projects
                    .insert("/src/api".into(), "payments".into());
            }
            let mut screen = opened(home, true, cols, rows);
            press(&mut screen, Code::Char('A'), 1_000);
            press(&mut screen, Code::Tab, 2_000);
            let before = text(&mut screen);
            for words in ["payments", "code-eu", "Payer", "Charges", "↑↓", "Esc"] {
                assert!(before.contains(words), "{cols} missing {words}\n{before}");
            }
            if bound {
                assert!(before.contains("vapor connections here"), "{before}");
                assert!(!before.contains("tools"), "{before}");
            }
            press(&mut screen, Code::Down, 3_000);
            let chosen = text(&mut screen);
            let client = if cols == 40 { "Cdx" } else { "Codex" };
            assert!(chosen.lines().next().unwrap().contains(client), "{chosen}");
            for words in ["payments", "Payments", "Pinned", "choose", "Esc undo"] {
                assert!(chosen.contains(words), "{cols} missing {words}\n{chosen}");
            }
            press(&mut screen, Code::Esc, 4_000);
            assert!(!text(&mut screen).contains("Pinned"));
            press(&mut screen, Code::Enter, 5_000);
            assert!(text(&mut screen).contains("code-eu"));
        }
    }
}

// [prompt.models] [usage.actions] [screen.widths]
#[test]
fn a_returning_subscriber_finds_api_setup_in_the_model_list() {
    for cols in [40, 60, 80, 120] {
        let mut screen = opened(sample::quiet(), true, cols, 12);
        press(&mut screen, Code::Tab, 1_000);
        let shown = text(&mut screen);
        for words in ["API or cloud", "vapor connections add", "Opus"] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        press(&mut screen, Code::Esc, 2_000);
        assert!(!text(&mut screen).contains("vapor connections add"));
    }
}

// [settings.first-run] [usage.actions] [screen.widths]
#[test]
fn offline_setup_is_visible_before_rex_is_installed() {
    for cols in [40, 60, 80, 120] {
        let mut home = sample::first_run();
        home.rex = Rex::NotInstalled;
        let mut screen = opened(home, false, cols, 12);
        let shown = text(&mut screen);
        for words in ["API or cloud", "vapor connections add", "Get Rex"] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        assert!(!shown.contains("each session"), "{shown}");
    }
}

// [prompt.choice] [screen.widths] [settings.first-run] [usage.actions]
#[test]
fn strict_access_hides_subscription_setup_even_when_a_snapshot_contains_old_logins() {
    for cols in [40, 60, 80, 120] {
        for state in ["empty", "invalid", "approved"] {
            let mut home = sample::defaults();
            let policy = &mut home.choices.connection_policy;
            policy.managed = true;
            policy.managed_preferences = true;
            policy.connections_only = state != "invalid";
            if state == "approved" {
                home.choices.connections = sample::connections().choices.connections;
            }
            home.choices.connections_invalid = state == "invalid";
            let mut screen = opened(home, false, cols, 24);
            let verify = |shown: &str| {
                for words in [
                    "Add a login",
                    "Sign in",
                    "subscription login",
                    "Switch logins",
                    "Settings",
                    "Opus",
                    "Fable",
                    "OpenRouter",
                    "Mission",
                    "effort",
                    "Review setup",
                ] {
                    assert!(
                        !shown.contains(words),
                        "{cols} {state} leaked {words}\n{shown}"
                    );
                }
            };
            verify(&text(&mut screen));
            press(&mut screen, Code::F4, 1_000);
            verify(&text(&mut screen));
            press(&mut screen, Code::Char('?'), 2_000);
            verify(&text(&mut screen));
            press(&mut screen, Code::Esc, 3_000);
            press(&mut screen, Code::Tab, 4_000);
            let list = text(&mut screen);
            verify(&list);
            if state == "approved" {
                assert!(
                    list.contains("payments") && list.contains("Payer"),
                    "{list}"
                );
            } else {
                assert!(
                    list.contains("administrator") && list.contains("vapor connections here"),
                    "{list}"
                );
                assert!(
                    !list.contains("↑↓ pick") && !list.contains("start"),
                    "{list}"
                );
            }
        }
    }
}

// [prompt.choice] [screen.widths] [screen.guard]
#[test]
fn remembering_a_connection_stays_in_view_when_the_list_scrolls_and_waits_for_a_moved_row() {
    for cols in [40, 60, 80, 120] {
        let mut home = sample::connections();
        home.choices.connection_policy.managed = true;
        home.choices.connection_policy.managed_preferences = true;
        home.choices.connection_policy.connections_only = true;
        let mut screen = opened(home.clone(), false, cols, 12);
        screen.input(Input::Paste("Check the build".into()), 1_000);
        press(&mut screen, Code::Tab, 1_500);
        for n in 1..=4 {
            press(&mut screen, Code::Down, 1_500 + 500 * n);
        }
        let shown = text(&mut screen);
        for words in ["search", "Research", "Ctrl+S", "default", "choose", "Esc"] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        home.choices.connections.reverse();
        home.version += 1;
        screen.daemon(all(home), 4_000);
        screen.frame();
        let save = Key {
            ctrl: true,
            ..Key::plain(Code::Char('s'))
        };
        screen.input(Input::Key(save), 4_050);
        assert!(
            !screen
                .effects()
                .iter()
                .any(|e| matches!(e, Effect::Ask(_, HomeRequest::ChangeDefault { .. })))
        );
        screen.input(Input::Key(save), 4_500);
        let confirmation = text(&mut screen);
        assert!(
            confirmation.contains("Research") && confirmation.contains("Cancel"),
            "{cols} {confirmation}"
        );
        screen.shown(4_600);
        let actions = press(&mut screen, Code::Enter, 5_100);
        assert!(actions.iter().any(|e| matches!(e, Effect::Ask(_, HomeRequest::ChangeDefault{edit:vapor_proto::home::DefaultEdit::Connection{selection,folder,..},..}) if selection.id=="search" && folder.as_deref()==Some("/src/api"))), "{cols} {actions:?}");
        assert!(
            !actions
                .iter()
                .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Start { .. })))
        );
        assert_eq!(draft(&screen), "Check the build");
    }
}

// [prompt.choice] [prompt.default] [screen.widths]
#[test]
fn a_short_team_picker_shows_defaults_before_anybody_chooses_a_client() {
    for cols in [40, 60, 80, 120] {
        let mut home = sample::connections();
        let policy = &mut home.choices.connection_policy;
        policy.managed = true;
        policy.managed_preferences = true;
        policy.connections_only = true;
        for i in [1, 2] {
            let c = &home.choices.connections[i];
            policy.defaults.insert(
                c.source.provider(),
                vapor_proto::connection::ConnectionDefault {
                    id: c.id.clone(),
                    revision: c.revision.clone(),
                    admin: i == 1,
                    stale: false,
                },
            );
        }
        let mut screen = opened(home, false, cols, 12);
        let first = text(&mut screen);
        for words in ["defaults", "Codex", "Claude"] {
            assert!(first.contains(words), "{cols} missing {words}\n{first}");
        }
        assert!(!first.contains("Pinned"), "{first}");
        screen.input(Input::Paste("Check the build".into()), 1_000);
        for ms in [1_500, 2_000] {
            let effects = press(&mut screen, Code::Enter, ms);
            assert!(
                !effects
                    .iter()
                    .any(|e| matches!(e, Effect::Ask(_, HomeRequest::Start { .. })))
            );
        }
        let shown = text(&mut screen);
        for words in ["Codex", "Team default", "tools", "Payer", "fallback"] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        assert!(!shown.contains("Pinned"), "{shown}");
        press(&mut screen, Code::Down, 2_500);
        let picked = text(&mut screen);
        assert!(
            picked.lines().next().unwrap().contains("tools") && picked.contains("Pinned"),
            "{picked}"
        );
        press(&mut screen, Code::Esc, 3_000);
        assert_eq!(draft(&screen), "Check the build");
        assert!(!text(&mut screen).contains("Pinned"));
    }
}

// [settings.first-run] [screen.widths] [screen.foot]
#[test]
fn local_models_opens_from_settings_selects_model_and_preserves_prompt_draft() {
    use crate::first_run::{LocalModelInfo, LocalState, OllamaStatus};
    use vapor_proto::settings::LocalChoice;

    let gib = 1024 * 1024 * 1024_u64;
    let state = LocalState {
        status: OllamaStatus::Running,
        ram_bytes: Some(36 * gib),
        free_disk_bytes: Some(120 * gib),
        installed: vec![LocalModelInfo {
            id: "qwen3.5:9b".into(),
            size_bytes: 6_550_825_550,
            loaded: false,
        }],
        can_brew: true,
        brew_installed: true,
    };

    for cols in [40, 54, 80, 120] {
        let mut parts = parts();
        parts[Which::Setup as usize] =
            Box::new(FirstRun::showing_local(computer(true), state.clone()));
        let mut screen = Screen::new(parts, None, None);
        screen.clock(sample::NOW, 3_600);
        screen.resize(cols, 28);
        screen.daemon(all(sample::quiet()), 0);
        screen.frame();
        screen.shown(0);

        screen.input(Input::Paste("Keep my draft".into()), 1_000);
        screen.frame();
        screen.shown(1_000);

        assert!(press(&mut screen, Code::F4, 2_000).is_empty());
        assert_eq!(screen.focus, Which::Usage);
        let settings_text = text(&mut screen);
        assert!(
            settings_text.contains("Local models"),
            "{cols}\n{settings_text}"
        );

        assert!(press(&mut screen, Code::Char('l'), 3_000).is_empty());
        assert_eq!(screen.focus, Which::Setup);
        assert!(screen.starting());
        let shown = text(&mut screen);
        assert!(shown.contains("LOCAL MODELS"), "{cols}\n{shown}");
        assert!(shown.contains("qwen3.5:9b"), "{cols}\n{shown}");
        assert!(shown.contains("muse-glimmer-1.5:30b"), "{cols}\n{shown}");

        // Narrow 30-column resize renders without overflowing or losing the heading.
        screen.resize(30, 28);
        let narrow = text(&mut screen);
        assert!(narrow.contains("LOCAL MODELS"), "30\n{narrow}");
        assert!(narrow.contains("qwen3.5:9b"), "30\n{narrow}");
        screen.resize(cols, 28);
        screen.frame();
        screen.shown(3_100);

        // Pressing Enter on the first installed model emits LocalChoice::Use.
        let effects = press(&mut screen, Code::Enter, 4_000);
        let number = match effects.as_slice() {
            [
                Effect::Ask(
                    number,
                    HomeRequest::Set {
                        to,
                        quality: None,
                        local_model: Some(LocalChoice::Use(model)),
                        confirm: false,
                    },
                ),
            ] if to.is_empty() && model == "qwen3.5:9b" => *number,
            other => panic!("unexpected effects at {cols}: {other:?}"),
        };
        screen.daemon(FromDaemon::Reply(number, HomeReply::Done), 4_100);
        assert_eq!(screen.focus, Which::Setup);
        assert!(screen.starting());
        let after = text(&mut screen);
        assert!(
            after.contains("Active local model:") && after.contains("(idle)"),
            "{cols}\n{after}"
        );
        assert!(after.contains("Warm up now"), "{cols}\n{after}");

        // Esc closes Local models and returns to the prompt with the draft intact.
        assert!(press(&mut screen, Code::Esc, 5_000).is_empty());
        assert_eq!(screen.focus, Which::Prompt);
        assert!(!screen.starting());
        assert_eq!(draft(&screen), "Keep my draft");

        // The Local models tap is independent of the neighboring Review setup action.
        assert!(press(&mut screen, Code::F4, 6_000).is_empty());
        screen.shown(6_000);
        let local = tap_words(screen.frame(), "Local models").expect("Local models in Settings");
        screen.input(local, 7_000);
        assert_eq!(screen.focus, Which::Setup);
        let shown = text(&mut screen);
        assert!(shown.contains("LOCAL MODELS"), "{cols}\n{shown}");
        assert_eq!(draft(&screen), "Keep my draft");
    }
}

// [settings.first-run] [screen.widths]
#[test]
fn local_models_mid_pull_esc_preserves_draft_and_defaults_auto_enter_when_enabled() {
    use crate::first_run::{Computer, LocalState, OllamaStatus, Program, PullProgress};
    use std::sync::{Arc, Mutex, mpsc::channel};
    use std::time::Duration;
    use vapor_proto::settings::Setting;

    #[derive(Debug)]
    struct PullStub {
        here: Here,
        state: LocalState,
        gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl Computer for PullStub {
        fn look(&self, report: &mut dyn FnMut(Here) -> bool) {
            let _ = report(self.here.clone());
        }
        fn add(&self, _clients: &[Client]) -> Result<(), String> {
            Ok(())
        }
        fn sign_in(&self, _client: Client) -> Result<(), String> {
            Ok(())
        }
        fn show_page(&self, _program: Program) -> Result<(), String> {
            Ok(())
        }
        fn lacks_key(&self) -> bool {
            false
        }
        fn add_key(&self) -> Result<(), String> {
            Ok(())
        }
        fn probe_local(&self) -> LocalState {
            self.state.clone()
        }
        fn pull_ollama(
            &self,
            _model: &str,
            cancel: &std::sync::atomic::AtomicBool,
            on_progress: &mut dyn FnMut(PullProgress) -> bool,
        ) -> Result<(), String> {
            if !on_progress(PullProgress {
                status: "pulling layer".into(),
                completed: 9_617_282_382,
                total: 19_234_564_765,
            }) {
                return Err("Download cancelled.".into());
            }
            if let Some(rx) = self.gate.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("Download cancelled.".into());
            }
            if !on_progress(PullProgress {
                status: "pulling layer".into(),
                completed: 14_000_000_000,
                total: 19_234_564_765,
            }) {
                return Err("Download cancelled.".into());
            }
            Ok(())
        }
    }

    let gib = 1024 * 1024 * 1024_u64;
    let (release_pull, pull_gate) = channel();
    let stub = Arc::new(PullStub {
        here: computer(true),
        state: LocalState {
            status: OllamaStatus::Running,
            ram_bytes: Some(36 * gib),
            free_disk_bytes: Some(120 * gib),
            installed: Vec::new(),
            can_brew: true,
            brew_installed: true,
        },
        gate: Mutex::new(Some(pull_gate)),
    });
    let (wake_tx, wake_rx) = channel();
    let part = FirstRun::new(stub, move || {
        let _ = wake_tx.send(());
    });
    let patience = Duration::from_secs(10);
    wake_rx.recv_timeout(patience).unwrap();
    wake_rx.recv_timeout(patience).unwrap();

    let mut parts = parts();
    parts[Which::Setup as usize] = Box::new(part);
    let mut screen = Screen::new(parts, None, None);
    screen.clock(sample::NOW, 3_600);
    screen.resize(80, 28);
    screen.daemon(all(sample::quiet()), 0);
    screen.frame();
    screen.shown(0);

    screen.input(Input::Paste("Draft stays safe".into()), 1_000);
    screen.frame();
    screen.shown(1_000);

    assert!(press(&mut screen, Code::F4, 2_000).is_empty());
    assert!(press(&mut screen, Code::Char('l'), 3_000).is_empty());
    wake_rx.recv_timeout(patience).unwrap();
    screen.learned(3_100);
    screen.frame();
    screen.shown(3_100);

    // Start pulling the first curated model.
    assert!(press(&mut screen, Code::Enter, 4_000).is_empty());
    wake_rx.recv_timeout(patience).unwrap();
    screen.learned(4_100);
    screen.frame();
    screen.shown(4_100);
    assert!(screen.is_busy());
    let during = text(&mut screen);
    assert!(
        during.contains("Downloading muse-glimmer-1.5:30b") && during.contains("Cancel pull"),
        "{during}"
    );

    // Mid-pull Esc cancels cleanly without leaving Local models or dropping the prompt draft.
    assert!(press(&mut screen, Code::Esc, 5_000).is_empty());
    assert_eq!(screen.focus, Which::Setup);
    assert_eq!(draft(&screen), "Draft stays safe");
    release_pull.send(()).unwrap();
    wake_rx.recv_timeout(patience).unwrap();
    screen.learned(5_100);
    screen.frame();
    screen.shown(5_100);
    assert!(!screen.is_busy());
    assert!(text(&mut screen).contains("Download cancelled."));

    // Next Esc returns to the prompt with the draft untouched.
    assert!(press(&mut screen, Code::Esc, 6_000).is_empty());
    assert_eq!(screen.focus, Which::Prompt);
    assert!(!screen.starting());
    assert_eq!(draft(&screen), "Draft stays safe");

    // First-run Keep these auto-enters Local models when Local question hints is enabled
    // without a saved local_model.
    let mut defaults_screen = opened(sample::defaults(), true, 80, 32);
    defaults_screen.frame();
    defaults_screen.shown(0);
    assert_eq!(defaults_screen.focus, Which::Setup);
    press(&mut defaults_screen, Code::Up, 1_000);
    press(&mut defaults_screen, Code::Up, 1_500);
    press(&mut defaults_screen, Code::Char(' '), 2_000);
    assert!(
        text(&mut defaults_screen).contains("[✓] Local question hints"),
        "{}",
        text(&mut defaults_screen)
    );
    press(&mut defaults_screen, Code::End, 2_500);
    let effects = press(&mut defaults_screen, Code::Enter, 3_500);
    let number = match effects.as_slice() {
        [
            Effect::Ask(
                number,
                HomeRequest::Set {
                    to, confirm: true, ..
                },
            ),
        ] if to.get(&Setting::QuestionHints) == Some(&true) => *number,
        other => panic!("unexpected defaults effects: {other:?}"),
    };
    defaults_screen.daemon(FromDaemon::Reply(number, HomeReply::Done), 3_600);
    assert_eq!(defaults_screen.focus, Which::Setup);
    assert!(defaults_screen.starting());
    assert!(
        text(&mut defaults_screen).contains("LOCAL MODELS"),
        "{}",
        text(&mut defaults_screen)
    );
}

// [screen.select] [screen.guard] [limit.other-client] A paste belongs to the
// amount, even during review. Enter must never send it to a client.
#[test]
fn the_weekly_limit_keeps_a_paste_out_of_the_prompt() {
    use vapor_proto::home::{DefaultEdit, PaidFallback};
    for (cols, rows) in [(40, 12), (60, 24), (120, 32)] {
        let mut home = sample::quiet();
        home.choices.paid_fallback = Some(PaidFallback {
            enabled: false,
            weekly: None,
            revision: [1; 32],
        });
        let mut screen = opened(home, true, cols, rows);
        screen.input(Input::Paste("Keep my draft".into()), 1_000);
        let mut ms = 1_000;
        let key = |screen: &mut Screen, ms: &mut u64, code| {
            screen.frame();
            screen.shown(*ms);
            *ms += 500;
            press(screen, code, *ms)
        };
        for code in [Code::F4, Code::Char('n'), Code::Home]
            .into_iter()
            .chain([Code::Down; 5])
            .chain([Code::Enter])
        {
            assert!(key(&mut screen, &mut ms, code).is_empty());
        }
        for amount in ["$7.25", "5.00"] {
            screen.input(Input::Paste(amount.into()), ms + 100);
            assert_eq!(draft(&screen), "Keep my draft", "{}", text(&mut screen));
            assert!(key(&mut screen, &mut ms, Code::Enter).is_empty());
            let shown = text(&mut screen);
            assert!(
                shown.contains("Set weekly limit") && shown.contains(amount),
                "{shown}"
            );
        }
        let save = key(&mut screen, &mut ms, Code::Enter);
        assert!(matches!(
            save.as_slice(),
            [Effect::Ask(_, HomeRequest::ChangeDefault {
                edit: DefaultEdit::WeeklyAllowance {amount,..}, ..
            })] if amount=="5.00"
        ));
        assert_eq!(draft(&screen), "Keep my draft");
    }
}

// [settings.now] [limit.other-client] [screen.guard] [screen.widths]
#[test]
fn paid_fallback_shows_the_cap_and_automatic_spending_before_confirmation() {
    use vapor_proto::home::{DefaultEdit, PaidFallback};
    for (cols, rows) in [(40, 12), (40, 24), (60, 24), (80, 32), (120, 32)] {
        let mut home = sample::quiet();
        home.choices.paid_fallback = Some(PaidFallback {
            enabled: false,
            weekly: Some("$7.25".into()),
            revision: [1; 32],
        });
        let mut screen = opened(home, true, cols, rows);
        let mut at = 1_000;
        let mut key = |screen: &mut Screen, code| {
            screen.frame();
            screen.shown(at);
            at += 500;
            press(screen, code, at)
        };
        for code in [Code::F4, Code::Char('n'), Code::Home] {
            key(&mut screen, code);
        }
        // The three model rows follow the subscription order.
        for _ in 0..4 {
            key(&mut screen, Code::Down);
        }
        for code in [Code::Enter, Code::Down, Code::Enter] {
            assert!(key(&mut screen, code).is_empty());
        }
        let shown = text(&mut screen);
        for word in [
            "$7.25",
            "$1",
            "$3",
            "OpenRouter",
            "OpenCode",
            "Mistral 5 Flash",
            "automatically",
            "cancel",
        ] {
            assert!(
                shown.contains(word),
                "{cols}×{rows} missing {word}\n{shown}"
            );
        }
        assert!(
            shown.contains("ZDR") || shown.contains("Retention"),
            "{shown}"
        );
        assert!(
            shown.contains("Allow paid fallback"),
            "{cols}×{rows}\n{shown}"
        );
        assert!(
            !shown.contains("Enlarge to review"),
            "{cols}×{rows}\n{shown}"
        );
        assert!(key(&mut screen, Code::Esc).is_empty());
        assert!(key(&mut screen, Code::Enter).is_empty());
        let save = key(&mut screen, Code::Enter);
        assert!(matches!(
            save.as_slice(),
            [Effect::Ask(
                _,
                HomeRequest::ChangeDefault {
                    edit: DefaultEdit::PaidFallback { enabled: true, .. },
                    ..
                }
            )]
        ));
    }
}

// [settings.now] [prompt.default] [screen.tap] [screen.widths]
#[test]
fn new_sessions_changes_one_client_and_cancel_keeps_the_prompt() {
    use vapor_proto::home::{Client, DefaultEdit, Family};

    for (cols, rows) in [(40, 32), (54, 24), (60, 32), (80, 32), (92, 24), (120, 32)] {
        let mut home = if rows == 24 {
            sample::busy()
        } else {
            sample::quiet()
        };
        home.choices.personal.revision = "seen".into();
        home.choices.connections = sample::connections().choices.connections;
        let mut screen = opened(home, true, cols, rows);
        screen.input(Input::Paste("keep this draft".into()), 1_000);
        screen.frame();
        screen.shown(1_000);
        if rows == 24 {
            assert!(screen.compact_usage());
        }
        assert!(press(&mut screen, Code::F4, 2_000).is_empty());
        let shown = text(&mut screen);
        assert!(shown.contains("New sessions"), "{cols}\n{shown}");
        assert!(press(&mut screen, Code::Char('n'), 3_000).is_empty());
        let shown = text(&mut screen);
        for label in [
            "Home starts with",
            "Claude Code",
            "Codex",
            "Antigravity",
            "Default effort",
        ] {
            assert!(shown.contains(label), "{cols} missing {label}\n{shown}");
        }
        let click = |screen: &mut Screen, words: &str, ms: u64| {
            screen.frame();
            screen.shown(ms - 500);
            let Some(input) = tap_words(screen.frame(), words) else {
                panic!("{cols} missing {words}\n{}", text(screen));
            };
            screen.input(input, ms);
            screen.frame();
            screen.effects()
        };
        assert!(click(&mut screen, "Automatic · Astra", 4_000).is_empty());
        let shown = text(&mut screen);
        for label in [
            "Subscription",
            "Automatic",
            "Sol",
            "payments",
            "Payments",
            "code-eu",
        ] {
            assert!(shown.contains(label), "{cols} missing {label}\n{shown}");
        }
        assert!(click(&mut screen, "payments", 5_000).is_empty());
        let shown = text(&mut screen);
        assert!(
            shown.contains("Cancel") && shown.contains("Payments"),
            "{cols}\n{shown}"
        );
        assert!(click(&mut screen, "Cancel", 6_000).is_empty());
        assert_eq!(draft(&screen), "keep this draft");
        let effects = click(&mut screen, "Sol", 7_000);
        assert!(
            matches!(&effects[..], [Effect::Ask(_, HomeRequest::ChangeDefault {
            revision, edit:DefaultEdit::Model {client:Client::Codex,model:Some(Family::Sol),effort:None,ultra:false,previous:None},
        })] if revision=="seen"),
            "{cols}\n{effects:?}"
        );
        assert_eq!(draft(&screen), "keep this draft");
    }
}

// [prompt.default] [screen.widths] [screen.guard]
#[test]
fn a_clipped_confirmation_waits_until_the_model_and_payer_are_visible() {
    let mut home = sample::connections();
    home.choices.connections[0].model = "large-model-name-".repeat(9);
    home.choices.connections[0].payer = "Accounting operations and infrastructure budget".into();
    let mut screen = opened(home, false, 40, 12);
    screen.input(Input::Paste("keep this draft".into()), 1_000);
    press(&mut screen, Code::Tab, 1_500);
    press(&mut screen, Code::Down, 2_000);
    screen.shown(2_100);
    let save = Key {
        ctrl: true,
        ..Key::plain(Code::Char('s'))
    };
    screen.input(Input::Key(save), 3_000);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Enlarge") && !shown.contains("↵ save"),
        "{shown}"
    );
    assert!(press(&mut screen, Code::Enter, 4_000).is_empty());
    screen.resize(80, 30);
    let shown = text(&mut screen);
    assert!(
        shown.contains("Accounting") && shown.contains("Cancel"),
        "{shown}"
    );
    screen.shown(4_500);
    let effects = press(&mut screen, Code::Enter, 5_000);
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Ask(_, HomeRequest::ChangeDefault { .. })]
        ),
        "{effects:?}"
    );
    assert_eq!(draft(&screen), "keep this draft");
}
