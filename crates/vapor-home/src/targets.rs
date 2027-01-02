// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Finds what a tap hit, and knows which rows have only just come to their place.
//!
//! A question can arrive under a finger that is already on its way down. A row that is new,
//! or that moved, takes no tap for a moment, and Enter can't answer it. Nobody can have read
//! words that have only just come into view, so they take no answer either.

use crate::controls::page_key;
use crate::layout::{Frame, Region, Row, What};
use crate::markdown::WebLink;
use crate::view::{Code, Cx, Part, Tap, Tone, Which};
use std::collections::HashMap;

/// How long, in milliseconds, a row must have stood still.
pub use vapor_core::presentation::HOLD_MS as HOLD;

/// What a tap hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub row: usize,
    pub which: Which,
    pub tap: Tap,
    /// Whether the words there are a button of their own. Otherwise the whole row takes the tap.
    pub button: bool,
    /// The cell, from the start of the row's `left`.
    pub cell: u16,
}

/// The last visible page can include a few lines of the next step.
/// Down from its text reaches the choices in one press. Once a choice
/// has focus the arrows move among the choices as usual.
pub(crate) fn leaves_last_page(frame: &Frame, which: Which, code: Code) -> bool {
    matches!(code, Code::Down | Code::PageDown)
        && which == Which::Queue
        && frame.pages.is_some_and(|pages| pages.at_end())
        && frame.target().is_some_and(|at| {
            let row = &frame.rows[at];
            row.which == which && page_key(&row.key).is_some()
        })
}

/// Finds what stands at this cell.
pub fn hit(frame: &Frame, col: u16, y: u16) -> Option<Hit> {
    let narrow = frame.cols <= 50;
    let there = |y| frame.at(col, y).filter(|at| !is_empty(&frame.rows[*at]));
    // On a narrow pane, the blank row under a line is there for a thumb.
    let above = y.checked_sub(1).filter(|_| narrow);
    let at = there(y).or_else(|| there(above?))?;
    let row = &frame.rows[at];
    let button = row
        .spots
        .iter()
        .filter_map(|spot| {
            let tap = spot.tap.as_ref()?;
            // A link and its controls own only their printed cells, even on a phone.
            let exact =
                WebLink::is_tap(tap) || tap.0.starts_with("link.") || tap.0 == "reader.links";
            let away = vapor_core::turn::reach(narrow, exact, y == row.y, col, spot.x, spot.width)?;
            Some((away, tap))
        })
        .min_by_key(|(away, _)| *away)
        .map(|(_, tap)| tap);
    Some(Hit {
        row: at,
        which: row.which,
        tap: button.or(row.tap.as_ref())?.clone(),
        button: button.is_some(),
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
        matches!(self, Self::Shown(ms) if vapor_core::presentation::held(ms, at))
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
    /// Two links with the same caption can lead to different pages.
    links: Vec<(u16, u16, Tap)>,
    /// A whole row can change its action while keeping its key, as a login does.
    tap: Option<Tap>,
    asks: bool,
    /// For an inline request, the row in its text, independent of its
    /// position among the title, actions, and other visible lines.
    review: Option<String>,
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
    /// The row of the terminal that the frame begins in. The rows below a session end where the
    /// terminal ends, so all of them move when their number changes.
    pub(crate) top: u16,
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

    /// Returns what it knew about the frame before this one.
    pub(crate) fn prepare(&mut self, frame: &Frame, by_daemon: bool) -> Self {
        let target = frame.target().unwrap_or(0);
        let top = self.top;
        let place = |row: &Row| (row.margins.from, top + row.y);
        let (x, y) = frame.rows.get(target).map_or((0, 0), place);
        let before: HashMap<_, _> = self.rows.iter().map(|s| ((s.item(), s.nth), s)).collect();
        let mut counts = HashMap::new();
        let mut rows = Vec::with_capacity(frame.rows.len());
        for row in &frame.rows {
            let (words, links) = words(row);
            let item = row.item();
            let count = counts.entry(item).or_insert(0);
            let nth = row.cut.before + *count;
            *count += 1;
            let place = place(row);
            let away = |at: u16, target: u16| i32::from(at) - i32::from(target);
            let from = (away(place.0, x), away(place.1, y));
            let old = before.get(&(item, nth));
            let old = old.filter(|old| {
                old.tap == row.tap
                    && old.words == words
                    && old.links == links
                    && old.review == row.review
            });
            let since = old.map_or(Since::Pending, |old| old.since);
            let still = old.filter(|old| old.place == place);
            let still = still.map_or(Since::Pending, |old| old.still);
            // The person may move the highlight meanwhile. That doesn't make a row older.
            let connection = row.which == Which::Prompt && row.key.starts_with("connection/");
            let old = old.filter(|old| {
                !by_daemon || (old.from == from && (!connection || old.place == place))
            });
            let came = old.map_or((by_daemon || row.asks).then_some(Since::Pending), |old| {
                old.came
            });
            rows.push(Seen {
                region: row.region,
                which: row.which,
                key: row.key.clone(),
                nth,
                words,
                links,
                tap: row.tap.clone(),
                asks: row.asks,
                review: row.review.clone(),
                more: row.more,
                place,
                from,
                since,
                still,
                came,
            });
        }
        let next = Self {
            rows,
            top,
            pending: true,
            target,
            whole: frame.whole,
        };
        std::mem::replace(self, next)
    }

    /// The row says and does the same as that row of an earlier frame, and so do the words that
    /// it is about.
    pub fn same(&self, row: usize, was: &Self, at: usize) -> bool {
        let does = |s: &Seen| {
            (
                s.nth,
                s.tap.clone(),
                s.words.clone(),
                s.links.clone(),
                s.review.clone(),
            )
        };
        let asks = |all: &Self, row| {
            let words = all.item(row).filter(|s| s.asks);
            words.map(does).collect::<Vec<_>>()
        };
        self.rows.get(row).map(does) == was.rows.get(at).map(does)
            && asks(self, row) == asks(was, at)
    }

    fn request_rows(&self) -> impl DoubleEndedIterator<Item = &Seen> {
        self.rows
            .iter()
            .filter(|row| row.asks && row.region == Region::Main)
    }

    /// Resume at the edge of the visible text, even if the previous page's
    /// mark still shows in the overlap.
    pub(crate) fn resume_page(
        &self,
        frame: &Frame,
        which: Which,
        code: Code,
        part: &mut dyn Part,
        cx: &Cx,
    ) -> bool {
        let Some(pages) = frame.pages else {
            return false;
        };
        let mut rows = self
            .request_rows()
            .filter(|row| row.which == which)
            .filter_map(|row| Some((row, page_key(&row.key)?.1 + row.nth)));
        let target = frame.target().map(|i| &frame.rows[i]);
        let Some(first) = rows.next() else {
            // Wrapped choices can occupy the entire first screen.
            return pages.at_top()
                && target.is_none()
                && matches!(code, Code::Up | Code::PageUp)
                && part.anchor_choices(0..0, cx);
        };
        let last = rows.next_back().unwrap_or(first);
        if target.is_some_and(|row| page_key(&row.key).is_none()) {
            // A tap on a pinned control keeps the current page underneath it.
            part.anchor_choices(first.1..last.1 + 1, cx);
            return false;
        }
        let (edge, down) = match code {
            Code::Down | Code::PageDown => (last.0, true),
            Code::Up | Code::PageUp => (first.0, false),
            _ => return false,
        };
        part.resume_page(&edge.key, edge.nth, down, cx)
    }

    /// The rows of the list that an answer is about and that have been in view for a moment,
    /// wherever they stood: the key of each, and its number among the rows with this key.
    pub fn in_view(&self, ms: u64) -> impl Iterator<Item = (Which, &str, usize)> {
        let rows = self.request_rows().filter(move |s| s.since.held(ms));
        rows.map(|s| match &s.review {
            Some(key) => (s.which, key.as_str(), 0),
            None => (s.which, s.key.as_str(), s.nth),
        })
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

    /// The terminal has had the row that Enter is about.
    pub(crate) fn is_out(&self) -> bool {
        let row = self.rows.get(self.target);
        row.is_some_and(|row| !matches!(row.since, Since::Pending))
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
/// everywhere, even when dim, as does what the person says yes to.
fn words(row: &Row) -> (String, Vec<(u16, u16, Tap)>) {
    let offer = row.which == Which::Setup && row.asks || row.is_settings_offer();
    // In the last row, the time and the meter of a recording change all the time beside the keys.
    let asks = row.which == Which::Queue && row.key != "foot";
    let mut links = Vec::new();
    let words = row
        .spots
        .iter()
        .filter_map(|s| match &s.what {
            What::Words(text, tone)
                if s.tap.is_some() || offer || asks && !matches!(tone, Tone::Dim | Tone::Soon) =>
            {
                if let Some(tap) = s.tap.as_ref().filter(|tap| WebLink::is_tap(tap)) {
                    links.push((s.x, s.width, tap.clone()));
                }
                Some(text.as_str())
            }
            What::Words(..)
            | What::Bar { .. }
            | What::Curve(_)
            | What::Preview(_)
            | What::Mark(_)
            | What::Switch { .. }
            | What::Keycap(_) => None,
        })
        .collect();
    (words, links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Input;
    use crate::layout::{Margins, Scroll, Spot, Stack};
    use crate::link::FromDaemon;
    use crate::sample;
    use crate::screen::{Effect, Screen, parts};
    use crate::view::{Code, Key, Line, Piece, Tone};
    use vapor_proto::home::{Home, HomeEvent, HomeRequest, Place};
    use vapor_proto::settings::Setting;

    fn frame(cols: u16, rows: Vec<Line>) -> Frame {
        Stack {
            parts: vec![(Which::Queue, rows)],
            ..Stack::default()
        }
        .place(cols, 20, &mut Scroll::default())
    }

    fn all(home: Home) -> FromDaemon {
        FromDaemon::Event(HomeEvent::All(Box::new(home)))
    }

    /// A tap on the first of these words, which can stand in more than one piece.
    fn on(frame: &Frame, words: &str) -> Option<Input> {
        let says = |spots: &[Spot]| {
            let text = spots.iter().filter_map(|spot| match &spot.what {
                What::Words(text, _) => Some(text.as_str()),
                _ => None,
            });
            text.collect::<String>().contains(words)
        };
        frame.rows.iter().find_map(|row| {
            let mut from = (0..row.spots.len()).rev();
            let col = row.spots[from.find(|at| says(&row.spots[*at..]))?].x;
            Some(Input::Tap { col, row: row.y })
        })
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

    // [sessions.chapters] [screen.guard]
    #[test]
    fn links_occupy_only_their_letters_and_a_new_address_needs_another_look() {
        let card = |address| {
            let link = crate::markdown::WebLink::parse(address).unwrap().tap();
            frame(
                40,
                vec![Line {
                    tap: Some(Tap("session".into())),
                    ..Line::new(
                        "summary",
                        vec![
                            Piece::new(Tone::Text, "Read "),
                            Piece::tap(Tone::Title, "report", link.0),
                            Piece::new(Tone::Text, " now"),
                        ],
                    )
                }],
            )
        };
        let first = card("https://example.org/one");
        let Some(Input::Tap { col, row }) = on(&first, "report") else {
            panic!()
        };
        let link = hit(&first, col, row).unwrap();
        assert!(crate::markdown::WebLink::is_tap(&link.tap));
        assert_eq!(hit(&first, col + 5, row).unwrap().tap, link.tap);
        for (x, y) in [(col - 1, row), (col + 6, row), (col, row + 1)] {
            assert_eq!(hit(&first, x, y).unwrap().tap.0, "session");
        }
        let mut targets = Targets::default();
        targets.note(&first, 0, true);
        assert!(targets.settled(link.row, HOLD));
        let next = card("https://example.org/two");
        let previous = targets.prepare(&next, true);
        targets.shown(HOLD);
        assert!(!targets.same(link.row, &previous, link.row));
        assert!(!targets.settled(link.row, 2 * HOLD - 1));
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
        let (col, row) = button(screen.frame(), "1 active");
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
        for (automatic, arrived, starts) in [
            (true, 2_100, false), // During the write.
            (true, 2_899, false),
            (true, 2_900, true),
            (false, 2_501, true), // Esc deliberately returned to the prompt.
        ] {
            let mut home = sample::morning(0);
            home.sessions.truncate(1);
            // The row that leads to these would keep the highlight in the list.
            home.recently_closed = 0;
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

    // [screen.guard] [settings.first-run]
    #[test]
    fn nobody_keeps_the_list_before_its_price_was_in_view() {
        let key = |code| Input::Key(Key::plain(code));
        for (cols, taps) in [
            (40, true),
            (40, false),
            (60, true),
            (80, false),
            (156, true),
        ] {
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(cols, 4);
            screen.daemon(all(sample::defaults()), 0);
            // People read it from the top. A key brings the button into view, and not the price.
            assert_eq!(on(screen.frame(), "Keep these"), None);
            screen.input(key(Code::Down), 100);
            let button = on(screen.frame(), "Keep these").unwrap();
            screen.effects();
            screen.input(button, 1_000);
            assert!(screen.effects().is_empty());
            screen.input(key(Code::Enter), 1_500);
            assert!(screen.effects().is_empty());

            screen.resize(cols, 24);
            let button = on(screen.prepare(), "Keep these").unwrap();
            screen.shown(2_000);
            screen.input_at(key(Code::Enter), 2_500, 2_399);
            assert!(screen.effects().is_empty());
            let frame = screen.frame();
            let words = |row: &Row| {
                let spots = row.spots.iter().filter_map(|s| match &s.what {
                    What::Words(text, _) => Some(text.as_str().trim().to_owned()),
                    _ => None,
                });
                spots.collect::<Vec<_>>().join(" ")
            };
            let asks = frame.rows.iter().filter(|row| row.asks).map(words);
            let asks = asks.collect::<Vec<_>>().join(" ");
            assert!(asks.contains("$0.20/day"), "{asks}");

            // The daemon changes what the button says yes to, and the button stays where it is.
            let mut later = sample::defaults();
            for row in &mut later.settings.rows {
                row.on &= row.setting != Setting::SummarizeSessions;
            }
            screen.daemon(all(later), 3_000);
            assert_eq!(on(screen.frame(), "Keep these").unwrap(), button);
            screen.effects();
            screen.input(button.clone(), 3_399);
            screen.input(key(Code::Enter), 3_399);
            assert!(screen.effects().is_empty());
            screen.frame();
            let answer = if taps { button } else { key(Code::Enter) };
            screen.input(answer, 3_799);
            let effects = screen.effects();
            let [Effect::Ask(_, HomeRequest::Set { to, confirm, .. })] = effects.as_slice() else {
                panic!("{effects:?}");
            };
            assert!(*confirm && !to[&Setting::SummarizeSessions]);
        }
    }

    // [screen.guard] [settings.now]
    #[test]
    fn settings_waits_for_the_readers_and_price_before_sending_a_yes() {
        let mut home = sample::quiet();
        for row in &mut home.settings.rows {
            row.on &= row.setting != Setting::SummarizeSessions;
        }
        let key = |code| Input::Key(Key::plain(code));
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.resize(80, 40);
        screen.daemon(all(home), 0);
        let settings = on(screen.frame(), "Settings").unwrap();
        screen.input(settings, 500);
        screen.input(key(Code::End), 600);
        screen.input(key(Code::Up), 650);
        screen.input(key(Code::Up), 700);
        screen.resize(40, 4);
        let frame = screen.frame();
        let tap = on(frame, "[ ] Summarize sessions").unwrap();
        assert!(on(frame, "$0.20/day").is_none());
        screen.effects();
        screen.input(tap, 1_200);
        screen.input(key(Code::Enter), 1_700);
        screen.input(key(Code::Char(' ')), 2_200);
        assert!(screen.effects().is_empty());

        screen.resize(80, 40);
        let frame = screen.frame();
        for visible in [
            "including Grok",
            "Claude,",
            "Codex,",
            "Antigravity.",
            "Max $0.20/day.",
        ] {
            assert!(on(frame, visible).is_some(), "{visible}");
        }
        screen.input(key(Code::Char(' ')), 2_599);
        assert!(screen.effects().is_empty());
        screen.input(key(Code::Char(' ')), 3_000);
        let effects = screen.effects();
        let [Effect::Ask(_, HomeRequest::Set { to, confirm, .. })] = effects.as_slice() else {
            panic!("{effects:?}");
        };
        assert!(!*confirm && to[&Setting::SummarizeIncludingGrok]);
    }

    // [screen.guard] [settings.now]
    #[test]
    fn a_tap_on_the_half_hidden_switch_for_summaries_shows_its_sentence() {
        let mut home = sample::quiet();
        for row in &mut home.settings.rows {
            row.on &= row.setting != Setting::SummarizeSessions;
        }
        for cols in [40, 80] {
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(80, 40);
            screen.daemon(all(home.clone()), 0);
            let settings = on(screen.frame(), "Settings").unwrap();
            screen.input(settings, 500);
            screen.resize(cols, 14);
            // The wheel stops where the switch comes into view. Its sentence ends below the edge.
            let tap = (0..60).find_map(|_| {
                screen.input(
                    Input::Wheel {
                        by: 1,
                        col: 4,
                        row: 0,
                    },
                    600,
                );
                on(screen.frame(), "[ ] Summarize sessions")
            });
            assert!(on(screen.frame(), "day.").is_none(), "{cols}");
            screen.effects();
            screen.input(tap.unwrap(), 1_100);
            assert!(screen.effects().is_empty(), "nobody has read all of it");
            let shown = on(screen.frame(), "day.").is_some();
            assert!(shown, "at {cols} columns the tap does nothing");

            let tap = on(screen.frame(), "[ ] Summarize sessions").unwrap();
            screen.input(tap, 1_600);
            let effects = screen.effects();
            let [Effect::Ask(_, HomeRequest::Set { to, .. })] = effects.as_slice() else {
                panic!("{effects:?}");
            };
            assert!(to[&Setting::SummarizeIncludingGrok]);
        }
    }

    // [screen.guard]
    #[test]
    fn a_switch_counts_while_the_button_is_out_of_view() {
        for cols in [40, 80] {
            let mut screen = Screen::new(parts(), None, None);
            screen.clock(sample::NOW, 0);
            screen.resize(cols, 14);
            screen.daemon(all(sample::defaults()), 0);
            // The wheel stops where the last switch comes into view. Its price is below the edge.
            let tap = (0..40).find_map(|_| {
                screen.input(
                    Input::Wheel {
                        by: 1,
                        col: 4,
                        row: 0,
                    },
                    100,
                );
                on(screen.frame(), "[✓] Summarize sessions")
            });
            let frame = screen.frame();
            assert!(on(frame, "Keep these").is_none() && on(frame, "$0.20/day").is_none());
            screen.effects();
            screen.input(tap.unwrap(), 1_000);
            assert!(screen.effects().is_empty(), "it waits for the button");
            assert!(on(screen.frame(), "[ ] Summarize sessions").is_some());
        }
    }

    // [screen.guard]
    #[test]
    fn shift_enter_waits_for_the_list_like_enter() {
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.daemon(all(sample::defaults()), 0);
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
            [Effect::Ask(_, HomeRequest::Set { confirm: true, .. })]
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
        use crate::first_run::{FirstRun, Found, Here, Startup};
        use vapor_proto::home::{Client, Rex};

        let here = Here {
            rex: Rex::Connected,
            startup: Startup::Automatic,
            login: false,
            clients: vec![(Client::Claude, Found::SignedIn)],
        };
        let enter = || Input::Key(Key::plain(Code::Enter));
        // The list of what Vapor does by itself comes first. The question about the key in Rex
        // is still there, but the first session goes before it.
        for (home, next) in [
            (sample::defaults(), Which::Setup),
            (sample::quiet(), Which::Prompt),
        ] {
            let mut parts = parts();
            parts[Which::Setup as usize] = Box::new(FirstRun::without_key(here.clone()));
            let mut screen = Screen::new(parts, None, None);
            screen.clock(sample::NOW, 0);
            screen.daemon(all(sample::first_run()), 0);
            screen.input(Input::Paste("saved draft".into()), 500);
            screen.input(Input::Key(Key::plain(Code::Tab)), 1_000);
            let frame = screen.frame();
            assert_eq!(frame.rows[frame.main().unwrap()].which, Which::Setup);

            screen.daemon(all(home), 2_000);
            let frame = screen.frame();
            assert!(frame.rows.iter().any(|row| row.which == Which::Setup));
            assert_eq!(frame.rows[frame.main().unwrap()].which, next);
            screen.effects();
            screen.input(enter(), 2_001);
            assert!(screen.effects().is_empty());
            screen.frame();
            screen.input(enter(), 2_401);
            let effects = screen.effects();
            let asked = effects.iter().find_map(|effect| match effect {
                Effect::Ask(_, request) => Some(request),
                _ => None,
            });
            match asked {
                Some(HomeRequest::Set { confirm: true, .. }) => {
                    assert_eq!(next, Which::Setup);
                    let saved = screen.save(None);
                    assert_eq!(saved.parts["prompt"]["field"]["text"], "saved draft");
                }
                Some(HomeRequest::Start { prompt, .. }) => {
                    assert_eq!((next, prompt.as_str()), (Which::Prompt, "saved draft"));
                }
                other => panic!("{other:?}"),
            }
        }
    }

    // [screen.guard]
    #[test]
    fn enter_reveals_a_hidden_tile_and_waits_for_it_to_stand_still() {
        let mut home = sample::many(40);
        home.recently_closed = 0;
        home.sessions
            .retain(|s| matches!(s.place, Place::Rex { .. }));
        let mut screen = Screen::new(parts(), None, None);
        screen.clock(sample::NOW, 0);
        screen.resize(220, 24);
        screen.daemon(all(home), 0);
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

        let col = tile.margins.left;
        screen.input(
            Input::Wheel {
                col,
                by: -100,
                row: 0,
            },
            1_950,
        );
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
        assert_eq!(screen.reading_session(), Some(key.as_str()));
    }

    // [queue.show-all]
    #[test]
    fn an_answer_waits_until_the_preview_has_shown_the_whole_request() {
        let beside = |rows: u16| {
            let mut short = answers();
            short[0].more = true;
            let mut frame = frame(60, short);
            let line = |n| Line {
                asks: true,
                ..Line::new("n1", vec![Piece::new(Tone::Text, format!("line {n}"))])
            };
            let lines = (0..9).map(line).collect();
            let (margins, mut scroll) = (Margins::around(60, 50), Scroll::default());
            let rows = 1..rows.saturating_sub(1);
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
