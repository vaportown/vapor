// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Random hands on texts that go on changing. A copy has the letters that were highlighted, a
//! highlight keeps its letters or goes away, and selecting does nothing else.

use super::changes::{hears, moment};
use super::*;

const SAYS: [&str; 9] = [
    "",
    "Short",
    "The retry starts before the lock is released, so two jobs write the same part of the file.",
    "鍵を回す鍵を回す鍵を回す鍵を回す鍵を回す鍵を回す鍵を回す鍵を回す",
    "👩‍🚀 é 🇧🇷 ☺\u{fe0f} and a/long/path/that/does/not/fit/into/one/row/of/a/narrow/window.rs",
    "one\n\ntwo\nthree\n\n\nfour",
    "    fn a() {\n        one()\n    }\n    fn b() {\n        one()\n    }",
    "- an item that is long enough to need a second row in most of the columns here\n- b",
    "| Name | Time |\n|---|---|\n| one | 2h |\n| two | 3h |",
];

const KEYS: [(Code, bool); 9] = [
    (Code::Esc, false),
    (Code::Char('c'), true),
    (Code::Copy, false),
    (Code::PageUp, false),
    (Code::PageDown, false),
    (Code::Up, false),
    (Code::Down, false),
    (Code::Tab, false),
    (Code::Char('x'), false),
];

const SIZES: [(u16, u16); 5] = [(40, 24), (80, 23), (99, 40), (164, 48), (240, 43)];

#[derive(Debug, Clone)]
enum Act {
    /// A session says this, after its other words or in their place.
    Says {
        id: usize,
        more: bool,
        text: usize,
    },
    /// The button goes down, the pointer moves so fast, and the button goes up. A session can
    /// say something in the middle.
    Drag(Vec<(u16, u16)>, u64, Option<usize>),
    /// Clicks at one place, so long after each other.
    Click((u16, u16), usize, u64),
    Wheel((u16, u16), i16),
    Key(usize),
    Size(usize),
    Wait(u64),
}

fn acts() -> impl Strategy<Value = Vec<Act>> {
    let cell = || (0..240_u16, 0..48_u16);
    // Most drags end near where they began.
    let step = (-30..30_i32, -4..5_i32);
    let near = (cell(), prop::collection::vec(step, 1..4)).prop_map(|((x, y), steps)| {
        let mut at = (i32::from(x), i32::from(y));
        let next = steps.into_iter().map(|(right, down)| {
            at = (at.0 + right, at.1 + down);
            (at.0.clamp(0, 239) as u16, at.1.clamp(0, 47) as u16)
        });
        std::iter::once((x, y)).chain(next).collect::<Vec<_>>()
    });
    let far = prop::collection::vec(cell(), 2..5);
    let says = (0..3_usize, any::<bool>(), 0..SAYS.len());
    let drag = (
        prop_oneof![3 => near, 1 => far],
        20..400_u64,
        prop::option::weighted(0.3, 0..SAYS.len()),
    );
    let act = prop_oneof![
        3 => says.prop_map(|(id, more, text)| Act::Says { id, more, text }),
        6 => drag.prop_map(|(cells, gap, says)| Act::Drag(cells, gap, says)),
        2 => (cell(), 1..4_usize, 60..500_u64).prop_map(|(at, n, gap)| Act::Click(at, n, gap)),
        1 => (cell(), -9..10_i16).prop_map(|(at, by)| Act::Wheel(at, by)),
        1 => (0..KEYS.len()).prop_map(Act::Key),
        1 => (0..SIZES.len()).prop_map(Act::Size),
        1 => (0..5_000_u64).prop_map(Act::Wait),
    ];
    prop::collection::vec(act, 1..14)
}

/// What a text says, without how the screen draws it: capitals for a heading, lines, charts, signs
/// that turn, and a bar between the rows of a highlight.
fn letters_of(text: &str) -> String {
    let drawn = |c: char| matches!(c, '|' | '\u{2500}'..='\u{28ff}' | '\u{fe00}'..='\u{fe0f}');
    let is_letter = |c: &char| !c.is_whitespace() && !drawn(*c);
    text.to_lowercase().chars().filter(is_letter).collect()
}

/// The highlighted letters of each row without what stands at its right end, such as an age or a
/// place in a list. That changes by itself.
fn own(screen: &mut Screen) -> Vec<String> {
    let rows = letters_in(screen, |row| {
        let all = row.selected.clone()?;
        let own = all.start..all.end.min(row.text.end);
        Some(if own.is_empty() { all } else { own })
    });
    let rows = rows.iter().map(|row| letters_of(row));
    rows.filter(|row| !row.is_empty()).collect()
}

/// Whether the rows follow each other in the text. Only what stood at the right end of one can
/// come between two of them, and that is short.
fn follow(rows: &[String], text: &str) -> bool {
    let mut ends: Option<Vec<usize>> = None;
    for row in rows {
        let near = |at: usize| match &ends {
            Some(ends) => ends.iter().any(|end| (*end..=end + 40).contains(&at)),
            None => true,
        };
        let begins = text.char_indices().map(|(at, _)| at);
        let begins = begins.filter(|at| text[*at..].starts_with(row) && near(*at));
        ends = Some(begins.map(|at| at + row.len()).collect());
    }
    ends.is_none_or(|ends| !ends.is_empty())
}

struct World {
    screen: Screen,
    ms: u64,
    seq: u64,
    /// The letters of the highlight.
    kept: Option<String>,
}

impl World {
    fn says(&mut self, id: usize, more: bool, text: usize) {
        let id = ["s0", "s1", "s2"][id];
        let mut moments = Vec::new();
        if more && let Some(recent) = self.screen.home.recent(id) {
            moments.clone_from(&recent.moments);
        }
        moments.push(moment(MomentKind::Said, SAYS[text]));
        self.seq += 1;
        hears(&mut self.screen, id, self.seq, moments, self.ms);
    }

    /// What the screen asks for. Whoever selects a text answers and starts nothing.
    fn copies(&mut self) -> Vec<String> {
        self.screen.frame();
        let (copies, others): (Vec<_>, Vec<_>) = self
            .screen
            .effects()
            .into_iter()
            .partition(|effect| matches!(effect, Effect::Copy(_)));
        let acts = |effect: &Effect| {
            let Effect::Ask(_, asked) = effect else {
                return false;
            };
            matches!(
                asked,
                HomeRequest::Answer { .. } | HomeRequest::Start { .. }
            )
        };
        assert!(copies.is_empty() || !others.iter().any(acts), "{others:?}");
        let words = copies.into_iter().filter_map(|copy| match copy {
            Effect::Copy(text) => Some(text),
            _ => None,
        });
        words.collect()
    }

    /// The highlight on a text to read has letters of what is `kept` and no others, except at the
    /// right end of a row.
    fn check(&mut self) {
        let lit = letters_of(&lit(&mut self.screen));
        if !self.screen.selection.reads() {
            self.kept = None;
            return;
        }
        let kept = self.kept.as_ref().expect("a highlight that nobody made");
        if !kept.contains(&lit) {
            let own = own(&mut self.screen);
            assert!(follow(&own, kept), "{own:?} isn't in {kept:?}");
        }
    }

    /// After a hand or a key, the whole highlight can be another one. Cmd+C says what it is.
    fn asks(&mut self) {
        let copied = self.copies();
        self.kept = None;
        if self.screen.selection.reads() {
            key(&mut self.screen, Code::Copy, false, self.ms);
            let all = self.copies().pop().unwrap_or_default();
            if let Some(copied) = copied.last() {
                assert_eq!(copied, &all);
            }
            self.kept = Some(letters_of(&all));
        }
    }

    fn act(&mut self, act: Act) {
        let (cols, rows) = (self.screen.cols, self.screen.rows);
        let inside = |(x, y): (u16, u16)| (x % cols, y % rows);
        match act {
            Act::Says { id, more, text } => self.says(id, more, text),
            Act::Drag(cells, gap, says) => {
                let cells: Vec<_> = cells.into_iter().map(inside).collect();
                down(&mut self.screen, cells[0], self.ms);
                for (n, cell) in cells[1..].iter().enumerate() {
                    self.ms += gap;
                    drag(&mut self.screen, *cell, self.ms);
                    if let Some(text) = says.filter(|_| n == 0) {
                        self.says(0, false, text);
                    }
                }
                let was = letters_of(&lit(&mut self.screen));
                // Until the hand has gone far enough for a drag, an older highlight is there.
                let selection = &self.screen.selection;
                let reads = selection.reads() && selection.is_growing();
                up(&mut self.screen, cells[cells.len() - 1], self.ms + 40);
                self.ms += 50;
                self.asks();
                // The highlight that the person saw is what got copied.
                if let Some(kept) = self.kept.as_ref().filter(|_| reads) {
                    assert!(kept.contains(&was), "{was:?} isn't in {kept:?}");
                }
            }
            Act::Click(cell, clicks, gap) => {
                for _ in 0..clicks {
                    down(&mut self.screen, inside(cell), self.ms);
                    up(&mut self.screen, inside(cell), self.ms + 40);
                    self.ms += gap;
                }
                self.asks();
            }
            Act::Wheel(cell, by) => {
                let (col, row) = inside(cell);
                self.screen.input(Input::Wheel { by, col, row }, self.ms);
            }
            Act::Key(n) => {
                let (code, ctrl) = KEYS[n];
                let before = own(&mut self.screen);
                key(&mut self.screen, code, ctrl, self.ms);
                let was = self.kept.take();
                self.asks();
                // No key here selects other words. The right end of a row changes by itself.
                if let Some(kept) = self.kept.clone().filter(|kept| was.as_ref() != Some(kept)) {
                    let was = was.expect("a highlight that a key made");
                    let same = follow(&before, &kept) && follow(&own(&mut self.screen), &was);
                    assert!(same, "{was:?} became {kept:?}");
                }
            }
            Act::Size(n) => {
                let (cols, rows) = SIZES[n];
                self.screen.resize(cols, rows);
            }
            Act::Wait(ms) => self.ms += ms,
        }
        self.check();
        self.ms += 600;
        self.screen.settle(self.ms);
        self.check();
    }
}

fn live(place: usize, acts: impl IntoIterator<Item = Act>) {
    let screen = match place {
        0 => pinned(false, 80),
        1 => pinned(true, 240),
        2 => opened(sample::busy(), true, 40, 24),
        _ => opened(sample::busy(), true, 164, 48),
    };
    let mut world = World {
        screen,
        ms: 10_000,
        seq: 1_000,
        kept: None,
    };
    for act in acts {
        world.act(act);
    }
}

fn walk(cases: u32) {
    let config = ProptestConfig {
        cases,
        max_shrink_iters: 2_000,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    proptest!(config, |(place in 0..4_usize, acts in acts())| {
        live(place, acts);
    });
}

// [screen.select] A short, quick drag right after another selects when the button goes up. Until
// then the older highlight is there.
#[test]
fn a_short_drag_after_another_copies_its_own_letters() {
    let first = Act::Drag(vec![(56, 23), (56, 22)], 20, None);
    let second = Act::Drag(vec![(2, 0), (5, 0)], 110, None);
    live(1, [first, second]);
}

// [screen.select]
#[test]
fn a_highlight_keeps_its_letters_whatever_comes() {
    walk(24);
}

#[test]
#[ignore = "It takes too long in a debug build. The speed test's build runs it."]
fn a_highlight_keeps_its_letters_on_thousands_of_days() {
    walk(3_000);
}
