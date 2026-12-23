// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Finds what a tap hit, and knows which rows have only just come to their place.
//!
//! A question can arrive under a finger that is already on its way down. A row that is new,
//! or that moved, takes no tap for a moment, and Enter can't answer it. Nobody can have read
//! words that have only just come into view, so they take no answer either.

use crate::layout::{Frame, Region, Row, What};
use crate::view::{Tap, Tone, Which};
use std::collections::HashMap;

/// How long, in milliseconds, a row must have stood still.
pub const HOLD: u64 = 400;

/// What a tap hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub row: usize,
    pub which: Which,
    pub tap: Tap,
    /// The cell, from the start of the row's `left`.
    pub cell: u16,
}

/// Finds what stands at this cell.
pub fn hit(frame: &Frame, col: u16, row: u16) -> Option<Hit> {
    let narrow = frame.cols <= 50;
    let there = |y| frame.at(col, y).filter(|at| !is_empty(&frame.rows[*at]));
    // On a narrow pane, the blank row under a line is there for a thumb.
    let above = row.checked_sub(1).filter(|_| narrow);
    let at = there(row).or_else(|| there(above?))?;
    let row = &frame.rows[at];
    let reach = if narrow { 2 } else { 0 };
    let tap = row
        .spots
        .iter()
        .filter_map(|spot| {
            let tap = spot.tap.as_ref()?;
            let end = spot.x + spot.width.max(1) - 1;
            let away = spot.x.saturating_sub(col).max(col.saturating_sub(end));
            Some((away, tap))
        })
        .filter(|(away, _)| *away <= reach)
        .min_by_key(|(away, _)| *away)
        .map(|(_, tap)| tap)
        .or(row.tap.as_ref())?;
    Some(Hit {
        row: at,
        which: row.which,
        tap: tap.clone(),
        cell: col.saturating_sub(row.start),
    })
}

fn is_empty(row: &Row) -> bool {
    row.spots.is_empty() && row.tap.is_none()
}

/// Layout can change several times before a single write. None of those
/// changes starts the wait until the terminal has taken the frame.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Since {
    Pending,
    Shown(u64),
}

impl Since {
    pub(crate) fn held(self, at: u64) -> bool {
        matches!(self, Self::Shown(ms) if at.saturating_sub(ms) >= HOLD)
    }

    pub(crate) fn show(&mut self, ms: u64) {
        if matches!(self, Self::Pending) {
            *self = Self::Shown(ms);
        }
    }
}

#[derive(Debug)]
struct Seen {
    /// The same item can stand in the list and beside it. Each of the two has its own rows.
    region: Region,
    which: Which,
    key: String,
    /// Counts the rows of one item, also those that the edge hides.
    nth: usize,
    /// A changed question or a button with a new label needs another look.
    words: String,
    /// A whole row can change its action while keeping its key, as a login does.
    tap: Option<Tap>,
    asks: bool,
    more: bool,
    /// The first cell of its column, and its row.
    place: (u16, u16),
    /// How far it stands from the highlight.
    from: (i32, i32),
    /// Since when it has been in view, and since when in this place.
    since: Since,
    still: Since,
    /// When the daemon brought it or moved it away from the highlight, or when words that
    /// have to be read came into view.
    came: Option<Since>,
}

impl Seen {
    /// The item that the row belongs to.
    fn item(&self) -> (Region, Which, &str) {
        (self.region, self.which, &self.key)
    }
}

/// When each row on screen came to its place.
#[derive(Debug, Default)]
pub struct Targets {
    rows: Vec<Seen>,
    pending: bool,
    /// The row that Enter is about.
    target: usize,
    /// The preview shows every row that an answer is about.
    whole: bool,
}

impl Targets {
    /// Notes a new frame. `by_daemon` says that the person didn't cause it.
    pub fn note(&mut self, frame: &Frame, ms: u64, by_daemon: bool) {
        self.prepare(frame, by_daemon);
        self.shown(ms);
    }

    pub(crate) fn shown(&mut self, ms: u64) {
        if !std::mem::take(&mut self.pending) {
            return;
        }
        for row in &mut self.rows {
            row.since.show(ms);
            row.still.show(ms);
            if let Some(came) = &mut row.came {
                came.show(ms);
            }
        }
    }

    pub(crate) fn prepare(&mut self, frame: &Frame, by_daemon: bool) {
        let target = frame.target().unwrap_or(0);
        let place = |row: &Row| (row.margins.from, row.y);
        let (x, y) = frame.rows.get(target).map_or((0, 0), place);
        let before: HashMap<_, _> = self.rows.iter().map(|s| ((s.item(), s.nth), s)).collect();
        let mut counts = HashMap::new();
        let mut rows = Vec::with_capacity(frame.rows.len());
        for row in &frame.rows {
            let words = words(row);
            let item = row.item();
            let count = counts.entry(item).or_insert(0);
            let nth = row.cut.before + *count;
            *count += 1;
            let place = place(row);
            let away = |at: u16, target: u16| i32::from(at) - i32::from(target);
            let from = (away(place.0, x), away(place.1, y));
            let old = before.get(&(item, nth));
            let old = old.filter(|old| old.tap == row.tap && old.words == words);
            let since = old.map_or(Since::Pending, |old| old.since);
            let still = old.filter(|old| old.place == place);
            let still = still.map_or(Since::Pending, |old| old.still);
            // The person may move the highlight meanwhile. That doesn't make a row older.
            let old = old.filter(|old| !by_daemon || old.from == from);
            let came = old.map_or((by_daemon || row.asks).then_some(Since::Pending), |old| {
                old.came
            });
            rows.push(Seen {
                region: row.region,
                which: row.which,
                key: row.key.clone(),
                nth,
                words,
                tap: row.tap.clone(),
                asks: row.asks,
                more: row.more,
                place,
                from,
                since,
                still,
                came,
            });
        }
        *self = Self {
            rows,
            pending: true,
            target,
            whole: frame.whole,
        };
    }

    /// The rows of the list that an answer is about and that have been in view for a moment,
    /// wherever they stood: the key of each, and its number among the rows with this key.
    pub fn in_view(&self, ms: u64) -> impl Iterator<Item = (Which, &str, usize)> {
        let there = |s: &&Seen| s.asks && s.region == Region::Main;
        let rows = self.rows.iter().filter(there);
        let rows = rows.filter(move |s| s.since.held(ms));
        rows.map(|s| (s.which, s.key.as_str(), s.nth))
    }

    /// The rows in view of the item that this row belongs to, in the same region.
    fn item(&self, row: usize) -> impl Iterator<Item = &Seen> {
        let of = self.rows.get(row).map(Seen::item);
        self.rows.iter().filter(move |s| Some(s.item()) == of)
    }

    /// The row, and the words that it is about, have stood still long enough for a tap.
    pub fn settled(&self, row: usize, ms: u64) -> bool {
        let still = |s: &Seen| s.still.held(ms);
        self.rows.get(row).is_some_and(still) && self.item(row).filter(|s| s.asks).all(still)
    }

    /// The item with the highlight didn't come, change, or get there by itself a moment ago,
    /// so Enter means it.
    pub fn steady(&self, ms: u64) -> bool {
        let mut item = self.item(self.target);
        item.all(|s| s.came.is_none_or(|came| came.held(ms))) && self.has_read(self.target, ms)
    }

    /// Someone who answers the item of this row can have read all of its words. When some of
    /// them are only in the preview, all of them have to have stood there for a moment.
    pub fn has_read(&self, row: usize, ms: u64) -> bool {
        let Some(at) = self.rows.get(row) else {
            return false;
        };
        if at.region == Region::Side || self.item(row).all(|s| !s.more) {
            return true;
        }
        let there = |s: &&Seen| s.asks && s.item() == (Region::Side, at.which, &at.key);
        let mut words = self.rows.iter().filter(there).peekable();
        self.whole && words.peek().is_some() && words.all(|s| s.still.held(ms))
    }
}

/// Titles and ages can change without changing the action. Button labels count
/// everywhere, even when dim, as do the words of the offer to write summaries.
fn words(row: &Row) -> String {
    let offer = matches!(row.which, Which::Sessions | Which::Setup) && row.asks;
    row.spots
        .iter()
        .filter_map(|s| match &s.what {
            What::Words(text, tone)
                if s.tap.is_some() || offer || row.which == Which::Queue && *tone != Tone::Dim =>
            {
                Some(text.as_str())
            }
            What::Words(..) | What::Bar { .. } | What::Curve(_) | What::Mark(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Input;
    use crate::layout::{Margins, Scroll, Stack};
    use crate::link::FromDaemon;
    use crate::sample;
    use crate::screen::{Effect, Screen, parts};
    use crate::view::{Code, Key, Line, Piece, Tone};
    use vapor_proto::home::{HomeEvent, HomeRequest, Place, Summaries};

    fn frame(cols: u16, rows: Vec<Line>) -> Frame {
        Stack {
            parts: vec![(Which::Queue, rows)],
            ..Stack::default()
        }
        .place(cols, 20, &mut Scroll::default())
    }

    fn shift_enter() -> Input {
        Input::Key(Key {
            shift: true,
            ..Key::plain(Code::Enter)
        })
    }

    fn answers() -> Vec<Line> {
        vec![
            Line {
                marked: true,
                asks: true,
                ..Line::new("n1", vec![Piece::new(Tone::Title, "Rotate the keys")])
            },
            Line::new(
                "n1",
                vec![
                    Piece::tap(Tone::On, " Allow once ", "once"),
                    Piece::new(Tone::Text, "  "),
                    Piece::tap(Tone::Text, " Reject ", "reject"),
                ],
            ),
            Line::blank(),
            Line {
                tap: Some(Tap("more".into())),
                ..Line::new("more", vec![Piece::new(Tone::Dim, "3 more need you")])
            },
        ]
    }

    #[test]
    fn a_tap_hits_the_word_that_was_drawn_there() {
        let frame = frame(80, answers());
        // Rows: blank, blank, title, answers, blank, more.
        let at = |col, row| hit(&frame, col, row).map(|h| (h.tap.0, h.cell));
        assert_eq!(at(2, 3), Some(("once".into(), 0)), "the padding counts");
        assert_eq!(at(13, 3), Some(("once".into(), 11)));
        assert_eq!(at(14, 3), None, "between two answers");
        assert_eq!(at(16, 3), Some(("reject".into(), 14)));
        assert_eq!(at(5, 2), None, "the title does nothing");
        assert_eq!(at(70, 5), Some(("more".into(), 67)), "the whole row counts");
        assert_eq!(at(5, 6), None);
        assert_eq!(at(5, 40), None);
    }

    #[test]
    fn a_thumb_may_miss_by_a_little_on_a_phone() {
        let frame = frame(40, answers());
        let at = |col, row| hit(&frame, col, row).map(|h| h.tap.0);
        assert_eq!(at(3, 3), Some("once".into()));
        assert_eq!(at(3, 4), Some("once".into()), "the blank row under it");
        assert_eq!(at(30, 6), Some("more".into()), "below the last row");
        assert_eq!(at(26, 3), None, "too far from any answer");
    }

    // [screen.guard]
    #[test]
    fn only_delivered_rows_age_even_when_layout_runs_between_keys() {
        let mut targets = Targets::default();
        let first = frame(80, answers());
        targets.prepare(&first, true);
        targets.prepare(&first, false);
        assert!(!targets.steady(5_000));
        assert!(!targets.settled(3, 5_000));
        assert_eq!(targets.in_view(5_000).count(), 0);
        targets.shown(5_000);
        targets.prepare(&first, false);
        targets.shown(5_300);
        assert_eq!(targets.in_view(5_399).count(), 0);
        assert_eq!(targets.in_view(5_400).count(), 1);
        assert!(targets.steady(5_400));
        assert!(targets.settled(3, 5_400));
    }

    // [screen.guard]
    #[test]
    fn a_row_that_just_came_or_moved_takes_no_tap_and_no_enter() {
        let mut targets = Targets::default();
        targets.note(&frame(80, answers()), 1_000, true);
        assert!(!targets.settled(3, 1_399));
        assert!(!targets.steady(1_399));
        assert!(targets.settled(3, 1_400));
        assert!(targets.steady(1_400));

        // The same frame again changes nothing, and neither does an age.
        let mut later = answers();
        later[0].right = vec![Piece::new(Tone::Dim, "waiting 5m")];
        targets.note(&frame(80, later), 5_000, true);
        assert!(targets.settled(3, 5_000));
        assert!(targets.steady(5_000));

        // The same prompt asks for something else. The answers under it stay where they are.
        let mut other = answers();
        other[0].left = vec![Piece::new(Tone::Title, "Delete the keys")];
        targets.note(&frame(80, other), 6_000, true);
        assert!(!targets.steady(6_399));
        assert!(!targets.settled(3, 6_399));
        assert!(targets.settled(5, 6_100), "another item didn't change");
        assert!(targets.steady(6_400));
        assert!(targets.settled(3, 6_400));

        // The person moved it, so Enter follows at once, but a tap still waits.
        let mut lower = answers();
        lower[0].left = vec![Piece::new(Tone::Title, "Delete the keys")];
        lower.insert(0, Line::new("n0", vec![Piece::new(Tone::Title, "Name it")]));
        targets.note(&frame(80, lower), 9_000, false);
        assert!(targets.steady(9_001));
        assert!(!targets.settled(3, 9_001));
    }

    /// The open queue with the highlight on one item, which shows more of its request.
    fn list(items: &[&str], at: &str) -> Frame {
        let line = |key: &str, words: &str| Line {
            asks: true,
            ..Line::new(key, vec![Piece::new(Tone::Text, words)])
        };
        let rows = items.iter().flat_map(|key| {
            let mut rows = vec![line(key, &format!("Run {key}"))];
            if *key == at {
                rows[0].marked = true;
                if key.starts_with("long") {
                    rows.push(line(key, "and delete the rest"));
                }
                rows.push(Line {
                    asks: false,
                    ..line(key, " Allow once ")
                });
            }
            rows
        });
        frame(80, rows.collect())
    }

    // [screen.guard]
    #[test]
    fn enter_waits_for_what_the_daemon_moved_under_the_next_key() {
        let mut targets = Targets::default();
        let mut enter = |items: &[&str], at: &str, ms: u64, by_daemon: bool| {
            targets.note(&list(items, at), ms, by_daemon);
            targets.steady(ms)
        };
        enter(&["a", "b", "c"], "a", 0, true);
        assert!(enter(&["a", "b", "c"], "a", 1_000, false));
        // An old item is ready as soon as the person moves to it.
        assert!(enter(&["a", "b", "c"], "b", 1_010, false));
        assert!(enter(&["a", "b", "c"], "a", 1_020, false));
        // A new one comes in where the next key goes.
        enter(&["a", "new", "b", "c"], "a", 2_000, true);
        assert!(!enter(&["a", "new", "b", "c"], "new", 2_100, false));
        assert!(!enter(&["a", "new", "b", "c"], "new", 2_399, false));
        assert!(enter(&["a", "new", "b", "c"], "new", 2_400, false));
        // One goes away, so the next key lands on the one after it.
        enter(&["a", "b", "c"], "a", 3_000, false);
        enter(&["a", "c"], "a", 4_000, true);
        assert!(!enter(&["a", "c"], "c", 4_100, false));
        assert!(enter(&["a", "c"], "c", 4_400, false));
        // The highlight itself stays where it is, so what happens around it doesn't matter.
        enter(&["c", "d"], "c", 5_000, true);
        assert!(enter(&["c", "d"], "c", 5_400, false));
        assert!(enter(&["b", "c", "d"], "c", 6_000, true));
        // It went to another item by itself.
        assert!(!enter(&["b", "d"], "d", 7_000, true));
    }

    // [screen.guard]
    #[test]
    fn end_and_enter_cannot_turn_on_summaries_before_the_price_is_shown() {
        let key = |code| Input::Key(Key::plain(code));
        for (cols, rows) in [(40, 8), (40, 24), (60, 24), (80, 24)] {
            let mut home = sample::morning(0);
            home.summaries = Summaries::NotAsked;
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(cols, rows);
            screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
            screen.input(
                Input::Key(Key {
                    ctrl: true,
                    ..Key::plain(Code::Char('f'))
                }),
                500,
            );
            screen.frame();
            screen.effects();
            // Both keys arrived in the same read. No frame went out between them.
            screen.input_at(key(Code::End), 1_000, 1_000);
            screen.input_at(key(Code::Enter), 1_000, 1_000);
            assert!(screen.effects().is_empty());
            let frame = screen.prepare();
            let offer = &frame.rows[frame.target().unwrap()];
            assert_eq!(offer.key, "offer");
            if rows == 8 {
                // Only the beginning fits, however long it stands there.
                let tap = Input::Tap {
                    col: offer.start,
                    row: offer.y,
                };
                screen.shown(2_000);
                screen.input(tap, 2_500);
                assert!(screen.effects().is_empty());
                screen.input(key(Code::Enter), 3_000);
                assert!(screen.effects().is_empty());
                // The search field alone cannot stand in for the offer.
                screen.input(Input::Wheel { col: 3, by: -100 }, 3_100);
                let frame = screen.frame();
                assert_eq!(frame.rows[frame.target().unwrap()].key, "find");
                screen.input(key(Code::Enter), 3_600);
                assert!(screen.effects().is_empty());
                screen.resize(cols, 24);
            }
            let frame = screen.prepare();
            let words = frame
                .rows
                .iter()
                .filter(|r| r.asks)
                .flat_map(|r| &r.spots)
                .filter_map(|s| match &s.what {
                    What::Words(text, _) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(words.join(" ").contains("cents a day"), "{words:?}");
            screen.shown(4_000);
            screen.input_at(key(Code::Enter), 4_500, 4_399);
            assert!(screen.effects().is_empty());
            screen.input(key(Code::Enter), 4_799);
            assert!(matches!(
                screen.effects().as_slice(),
                [Effect::Ask(_, HomeRequest::Summaries { on: true })]
            ));
        }
    }

    // [screen.guard]
    #[test]
    fn a_tap_or_enter_for_sign_in_cannot_add_a_login() {
        use crate::first_run::{FirstRun, Found, Here, Startup};
        use vapor_proto::home::{Client, Rex};

        let setup = |found| {
            let here = Here {
                rex: Rex::Connected,
                startup: Startup::Automatic,
                login: false,
                clients: vec![(Client::Codex, found)],
            };
            let mut parts = parts();
            parts[Which::Setup as usize] = Box::new(FirstRun::showing(here));
            let mut screen = Screen::new(parts, None, None);
            let home = HomeEvent::All(Box::new(sample::first_run()));
            screen.daemon(FromDaemon::Event(home), 0);
            // Move from the suggested button to the row for the client itself.
            screen.input(Input::Key(Key::plain(Code::Down)), 500);
            screen.frame().clone()
        };
        let before = setup(Found::SignedOut);
        let after = setup(Found::SignedIn);
        let at = before.target().unwrap();
        assert_eq!(after.target(), Some(at));
        let (sign_in, add) = (&before.rows[at], &after.rows[at]);
        assert_eq!(sign_in.key, "Codex");
        assert_eq!(sign_in.item(), add.item());
        assert_ne!(sign_in.tap, add.tap);

        let mut targets = Targets::default();
        targets.note(&before, 500, true);
        assert!(targets.settled(at, 999) && targets.steady(999));
        targets.note(&after, 1_000, true);
        assert!(!targets.settled(at, 1_399));
        assert!(!targets.steady(1_399));
        assert!(targets.settled(at, 1_400) && targets.steady(1_400));
    }

    // [screen.guard]
    #[test]
    fn a_tap_on_pause_cannot_resume_a_mission_that_just_paused() {
        use vapor_proto::home::{MissionAct, MissionState};

        let all = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
        let button = |frame: &Frame, label: &str| {
            frame
                .rows
                .iter()
                .find_map(|row| {
                    let spot = row.spots.iter().find(|s| {
                    matches!(&s.what, What::Words(text, _) if text.as_str().trim() == label)
                })?;
                    Some((spot.x, row.y))
                })
                .unwrap()
        };
        let mut home = sample::quiet();
        home.missions = sample::busy().missions;
        home.missions.truncate(1);
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.daemon(all(home.clone()), 0);
        let (col, row) = button(screen.frame(), "1 mission active");
        screen.input(Input::Tap { col, row }, 500);
        // Show the actions, then move from Open to Pause.
        screen.input(Input::Key(Key::plain(Code::Right)), 600);
        screen.input(Input::Key(Key::plain(Code::Right)), 700);
        let (col, row) = button(screen.frame(), "Pause");
        home.missions[0].state = MissionState::Paused;
        screen.daemon(all(home), 1_500);
        assert_eq!(button(screen.frame(), "Resume"), (col, row));
        screen.effects();
        screen.input(shift_enter(), 1_800);
        assert!(screen.effects().is_empty());
        screen.input(Input::Tap { col, row }, 1_899);
        assert!(screen.effects().is_empty());
        screen.input(Input::Tap { col, row }, 2_299);
        assert!(matches!(
            screen.effects().as_slice(),
            [Effect::Ask(
                _,
                HomeRequest::Mission {
                    act: MissionAct::Resume,
                    ..
                }
            )]
        ));
    }

    // [screen.letters]
    #[test]
    fn the_search_keeps_the_cursor_when_the_last_session_and_login_go_away() {
        let all = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
        let find = Key {
            ctrl: true,
            ..Key::plain(Code::Char('f'))
        };
        for cols in [40, 60, 80, 220] {
            for before in ["", "api"] {
                let mut screen = Screen::new(parts(), None, None);
                screen.clock(sample::NOW, 0);
                screen.resize(cols, 30);
                screen.daemon(all(sample::morning(0)), 0);
                screen.input(Input::Paste("draft".into()), 500);
                screen.input(Input::Key(find), 1_000);
                if !before.is_empty() {
                    screen.input(Input::Paste(before.into()), 1_100);
                }
                screen.frame();
                screen.daemon(all(sample::quiet()), 1_500);
                screen.frame();
                screen.daemon(all(sample::first_run()), 2_000);
                screen.frame();
                screen.input(Input::Paste("example".into()), 2_500);
                let frame = screen.frame();
                let field = frame.rows.iter().find(|r| r.cursor.is_some()).unwrap();
                assert_eq!(field.which, Which::Sessions);
                assert_eq!(field.key, "find");
                let expected = format!("{before}example");
                assert!(field.spots.iter().any(|spot| {
                    matches!(&spot.what, What::Words(text, _) if text.as_str() == expected)
                }));
                assert_eq!(screen.save(None).parts["prompt"]["field"]["text"], "draft");
            }
        }
    }

    // [screen.guard]
    #[test]
    fn enter_for_the_last_tile_cannot_start_the_draft_when_it_disappears() {
        let key = |code| Input::Key(Key::plain(code));
        let all = |home| FromDaemon::Event(HomeEvent::All(Box::new(home)));
        for (automatic, arrived, starts) in [
            (true, 2_100, false), // During the write.
            (true, 2_899, false),
            (true, 2_900, true),
            (false, 2_501, true), // Esc deliberately returned to the prompt.
        ] {
            let mut home = sample::morning(0);
            home.sessions.truncate(1);
            home.summaries = Summaries::Off;
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(220, 24);
            screen.daemon(all(home.clone()), 0);
            screen.input(Input::Paste("keep this draft".into()), 500);
            let find = Key {
                ctrl: true,
                ..Key::plain(Code::Char('f'))
            };
            screen.input(Input::Key(find), 1_000);
            screen.frame();
            // Close the search so only the tile can keep the highlight.
            screen.input(key(Code::Esc), 1_100);
            let frame = screen.frame();
            assert_eq!(frame.rows[frame.main().unwrap()].region, Region::Tiles);

            if automatic {
                home.sessions.clear();
                screen.daemon(all(home), 2_000);
            } else {
                screen.input(key(Code::Esc), 2_000);
            }
            let frame = screen.prepare();
            assert_eq!(frame.rows[frame.main().unwrap()].which, Which::Prompt);
            screen.shown(2_500);
            screen.effects();
            screen.input_at(key(Code::Enter), 3_000, arrived);
            let effects = screen.effects();
            if starts {
                assert!(effects.iter().any(|effect| matches!(effect,
                    Effect::Ask(_, HomeRequest::Start { prompt, .. }) if prompt == "keep this draft"
                )), "{effects:?}");
            } else {
                assert!(effects.is_empty(), "{effects:?}");
                assert_eq!(
                    screen.save(None).parts["prompt"]["field"]["text"],
                    "keep this draft"
                );
            }
        }
    }

    // [screen.guard] [usage.first-run]
    #[test]
    fn setup_waits_for_the_price_above_both_summary_buttons() {
        use vapor_proto::home::Client;

        let key = |code| Input::Key(Key::plain(code));
        let offer = |payer: &str| {
            let mut home = sample::quiet();
            home.summaries = Summaries::NotAsked;
            home.usage.logins.retain(|l| l.client == Client::Claude);
            home.usage.logins.truncate(1);
            home.usage.logins[0].name = payer.into();
            FromDaemon::Event(HomeEvent::All(Box::new(home)))
        };
        for (cols, on) in [(40, true), (40, false), (60, true), (80, false)] {
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(cols, 4);
            screen.daemon(offer("Work"), 0);
            screen.input(key(Code::Down), 100);
            if !on {
                screen.input(key(Code::Right), 200);
            }
            let button = |frame: &Frame| {
                let row = &frame.rows[frame.target().unwrap()];
                assert_eq!(row.which, Which::Setup);
                let label = if on { "Write summaries" } else { "No" };
                let spot = row.spots.iter().find(|s| {
                    matches!(&s.what, What::Words(text, _) if text.as_str().trim() == label)
                }).unwrap();
                Input::Tap {
                    col: spot.x,
                    row: row.y,
                }
            };
            let tap = button(screen.frame());
            screen.effects();
            screen.input(tap, 1_000);
            assert!(screen.effects().is_empty());
            screen.input(key(Code::Enter), 1_500);
            assert!(screen.effects().is_empty());

            screen.resize(cols, 24);
            let tap = button(screen.prepare());
            screen.shown(2_000);
            screen.input_at(key(Code::Enter), 2_500, 2_399);
            assert!(screen.effects().is_empty());

            // Only the name of the login that pays changes. The buttons stay put.
            screen.daemon(offer("Home"), 3_000);
            assert_eq!(button(screen.frame()), tap);
            screen.effects();
            screen.input(tap, 3_399);
            assert!(screen.effects().is_empty());
            screen.input(key(Code::Enter), 3_399);
            assert!(screen.effects().is_empty());
            let tap = button(screen.frame());
            screen.input(tap, 3_799);
            assert!(matches!(
                screen.effects().as_slice(),
                [Effect::Ask(_, HomeRequest::Summaries { on: answer })] if *answer == on
            ));
        }
    }

    // [screen.guard]
    #[test]
    fn shift_enter_waits_for_the_setup_offer_like_enter() {
        let mut home = sample::quiet();
        home.summaries = Summaries::NotAsked;
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        screen.input_at(Input::Key(Key::plain(Code::Down)), 100, 100);
        let frame = screen.prepare();
        assert_eq!(frame.rows[frame.target().unwrap()].which, Which::Setup);
        screen.shown(900);
        screen.effects();

        screen.input_at(shift_enter(), 1_400, 1_299);
        assert!(screen.effects().is_empty());
        // Releasing Shift between two presses doesn't make the second one count.
        screen.input(Input::Key(Key::plain(Code::Enter)), 1_500);
        assert!(screen.effects().is_empty());
        screen.input(shift_enter(), 1_900);
        assert!(matches!(
            screen.effects().as_slice(),
            [Effect::Ask(_, HomeRequest::Summaries { on: true })]
        ));
    }

    #[test]
    fn a_newline_in_the_prompt_does_not_count_as_a_first_enter() {
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        let home = HomeEvent::All(Box::new(sample::quiet()));
        screen.daemon(FromDaemon::Event(home), 0);
        screen.input(Input::Paste("first line".into()), 500);
        screen.input(shift_enter(), 501);
        assert_eq!(
            screen.save(None).parts["prompt"]["field"]["text"],
            "first line\n"
        );
        screen.input(Input::Key(Key::plain(Code::Enter)), 502);
        assert!(screen.effects().contains(&Effect::Started));
    }

    // [screen.guard]
    #[test]
    fn enter_for_setup_cannot_send_the_draft_when_the_first_login_arrives() {
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        // Setup still has a question after the login, but the prompt takes focus.
        let setup = |mut home: vapor_proto::home::Home| {
            home.summaries = Summaries::NotAsked;
            FromDaemon::Event(HomeEvent::All(Box::new(home)))
        };
        screen.daemon(setup(sample::first_run()), 0);
        screen.input(Input::Paste("saved draft".into()), 500);
        screen.input(Input::Key(Key::plain(Code::Tab)), 1_000);
        let frame = screen.frame();
        assert_eq!(frame.rows[frame.main().unwrap()].which, Which::Setup);

        screen.daemon(setup(sample::quiet()), 2_000);
        let frame = screen.frame();
        assert_eq!(frame.rows[frame.main().unwrap()].which, Which::Prompt);
        screen.effects();
        let enter = || Input::Key(Key::plain(Code::Enter));
        screen.input(enter(), 2_001);
        assert!(screen.effects().is_empty());
        screen.input(enter(), 2_401);
        assert!(screen.effects().iter().any(|effect| matches!(effect,
            Effect::Ask(_, HomeRequest::Start { prompt, .. }) if prompt == "saved draft"
        )));
    }

    // [screen.guard]
    #[test]
    fn enter_reveals_a_hidden_tile_and_waits_for_it_to_stand_still() {
        for summaries in [Summaries::NotAsked, Summaries::Off] {
            let mut home = sample::many(40);
            home.sessions
                .retain(|s| matches!(s.place, Place::Rex { .. }));
            home.summaries = summaries;
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(220, 24);
            screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
            screen.frame();
            let find = Key {
                ctrl: true,
                ..Key::plain(Code::Char('f'))
            };
            screen.input(Input::Key(find), 1_000);
            screen.frame();
            screen.input(Input::Key(Key::plain(Code::End)), 1_900);
            let frame = screen.frame();
            let tile = &frame.rows[frame.target().unwrap()];
            assert!(tile.marked && tile.region == Region::Tiles);
            let key = tile.key.clone();
            let expected = if summaries == Summaries::NotAsked {
                assert_eq!(key, "offer");
                HomeRequest::Summaries { on: true }
            } else {
                HomeRequest::Open {
                    session: key.clone(),
                    from: None,
                }
            };

            let col = tile.margins.left;
            screen.input(Input::Wheel { col, by: -100 }, 1_950);
            let frame = screen.frame();
            assert!(
                frame
                    .rows
                    .iter()
                    .any(|r| r.key == "find" && r.cursor.is_some())
            );
            assert!(
                !frame
                    .rows
                    .iter()
                    .any(|r| r.region == Region::Tiles && r.key == key)
            );
            assert_eq!(frame.target(), None);
            screen.effects();

            let enter = || Input::Key(Key::plain(Code::Enter));
            screen.input(enter(), 2_000);
            assert!(
                screen.effects().is_empty(),
                "the search field cannot stand in for {key}"
            );
            let frame = screen.prepare();
            assert_eq!(frame.rows[frame.target().unwrap()].key, key);
            // The terminal held up the write. The double Enter guard has already
            // expired when the next key arrives, but the tile is still new.
            screen.shown(2_300);
            screen.input(enter(), 2_699);
            assert!(screen.effects().is_empty());
            screen.frame();
            screen.input(enter(), 3_099);
            assert!(
                matches!(screen.effects().as_slice(), [Effect::Ask(_, request)] if *request == expected)
            );
        }
    }

    // [queue.show-all]
    #[test]
    fn an_answer_waits_until_the_preview_has_shown_the_whole_request() {
        let beside = |rows| {
            let mut short = answers();
            short[0].more = true;
            let mut frame = frame(60, short);
            let line = |n| Line {
                asks: true,
                ..Line::new("n1", vec![Piece::new(Tone::Text, format!("line {n}"))])
            };
            let lines = (0..9).map(line).collect();
            let (margins, mut scroll) = (Margins::around(60, 50), Scroll::default());
            frame.beside(margins, rows, Which::Queue, lines, &mut scroll);
            frame
        };
        let mut targets = Targets::default();
        let mut ready = |rows: u16, noted: u64, ms: u64| {
            targets.note(&beside(rows), noted, false);
            let title_answers_and_the_next_item = [2, 3, 5];
            let read = title_answers_and_the_next_item.map(|row| targets.has_read(row, ms));
            (targets.steady(ms), read)
        };
        let not_yet = (false, [false, false, true]);
        assert_eq!(ready(0, 0, 9_000), not_yet, "the preview has no rows");
        assert_eq!(ready(10, 10_000, 19_000), not_yet, "one of them is missing");
        assert_eq!(ready(11, 20_000, 20_399), not_yet);
        assert_eq!(ready(11, 20_000, 20_400), (true, [true; 3]));
    }

    // [queue.show-all]
    #[test]
    fn a_row_was_in_view_once_it_was_there_for_a_moment_wherever_it_stood() {
        // A request of 40 rows that all say the same, in a list with room for 10.
        let at = |offset| {
            let row = Line {
                asks: true,
                ..Line::new("n1", vec![Piece::new(Tone::Text, "sleep 5")])
            };
            let stack = Stack {
                parts: vec![(Which::Queue, vec![row; 40])],
                open: true,
                ..Stack::default()
            };
            let mut scroll = Scroll {
                offset,
                free: true,
                ..Scroll::default()
            };
            stack.place(80, 12, &mut scroll)
        };
        let rows = |targets: &Targets, ms| {
            let rows = targets.in_view(ms).map(|(_, _, nth)| nth);
            rows.collect::<Vec<_>>()
        };
        let mut targets = Targets::default();
        targets.note(&at(0), 1_000, false);
        assert!(rows(&targets, 1_399).is_empty());
        assert_eq!(rows(&targets, 1_400), Vec::from_iter(0..10));
        // The list moves under the eye, and the rows that stay in view go on counting.
        targets.note(&at(3), 1_300, false);
        assert_eq!(rows(&targets, 1_400), Vec::from_iter(3..10));
        assert_eq!(rows(&targets, 1_700), Vec::from_iter(3..13));
        // The wheel turns so fast that nobody sees what goes by.
        targets.note(&at(16), 2_000, false);
        targets.note(&at(30), 2_000, false);
        assert_eq!(rows(&targets, 2_400), Vec::from_iter(30..40));
    }

    // [queue.show-all]
    #[test]
    fn words_that_nobody_can_have_read_take_no_enter() {
        let mut targets = Targets::default();
        targets.note(&list(&["a", "long"], "a"), 0, false);
        assert!(!targets.steady(399));
        assert!(targets.steady(400));
        targets.note(&list(&["a", "long"], "long"), 1_000, false);
        assert!(!targets.steady(1_399), "its second row is new");
        assert!(targets.steady(1_400));
    }
}
