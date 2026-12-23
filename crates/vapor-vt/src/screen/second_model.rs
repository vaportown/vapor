// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A second model of a terminal, to hold [`VtScreen`] against. It has no parser and is slow:
//! a control is a value, and rows and characters move one at a time. It knows how wide each
//! text is, and does one thing or the other where terminals differ.

use std::ops::Range;

use super::{VtScreen, WIDE_END};
use proptest::prelude::*;

/// Drawn before the test begins, for another width. No control draws it again.
const OLD: char = '#';

/// Each has a width that everybody agrees on. The last ones begin with a narrow character that
/// gets wider.
const TEXTS: [(&str, usize); 11] = [
    ("a", 1),
    ("b", 1),
    (" ", 1),
    ("─", 1),
    ("e\u{301}", 1),
    ("日", 2),
    ("✅", 2),
    ("👍🏽", 2),
    ("👨\u{200d}👩", 2),
    ("❤\u{fe0f}", 2),
    ("1\u{fe0f}\u{20e3}", 2),
];

/// Each with a width that some terminal gives it. The mark belongs to the text before it, and
/// is disputed where there is none.
const DISPUTED: [(&str, usize); 6] = [
    ("🫩", 1),
    ("🫩", 2),
    ("\u{ad}", 0),
    ("\u{ad}", 1),
    ("क", 2),
    (MARK, 0),
];
const MARK: &str = "\u{301}";

#[derive(Clone, Debug)]
enum Control {
    Text(&'static str, usize),
    /// Return, line feed, backspace, or tab.
    Byte(u8),
    Escape(u8),
    Csi(Vec<u16>, u8),
    Mode(u16, bool),
    SoftReset,
}

impl Control {
    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Text(text, _) => text.as_bytes().to_vec(),
            Self::Byte(byte) => vec![*byte],
            Self::Escape(last) => vec![0x1b, *last],
            Self::Csi(numbers, last) => {
                let numbers: Vec<String> = numbers.iter().map(u16::to_string).collect();
                format!("\x1b[{}{}", numbers.join(";"), char::from(*last)).into_bytes()
            }
            Self::Mode(mode, on) => {
                format!("\x1b[?{mode}{}", if *on { 'h' } else { 'l' }).into_bytes()
            }
            Self::SoftReset => b"\x1b[!p".to_vec(),
        }
    }
}

fn control(texts: Vec<(&'static str, usize)>) -> impl Strategy<Value = Control> {
    use prop::sample::select;
    let number = prop_oneof![12 => 0u16..=9, 1 => Just(300u16)];
    prop_oneof![
        10 => select(texts).prop_map(|(text, width)| Control::Text(text, width)),
        3 => select(b"\r\n\x08\t".to_vec()).prop_map(Control::Byte),
        3 => select(b"78DEM".to_vec()).prop_map(Control::Escape),
        12 => (
            prop::collection::vec(number, 0..=2),
            select(b"ABCDEFGHIJKLMPSTXZ@`abdefmrsu".to_vec()),
        )
            .prop_map(|(numbers, last)| Control::Csi(numbers, last)),
        2 => (select(vec![7, 25, 47, 1047, 1048, 1049]), any::<bool>())
            .prop_map(|(mode, on)| Control::Mode(mode, on)),
        1 => select(b"hl".to_vec()).prop_map(|last| Control::Csi(vec![4], last)),
        3 => select(vec![0, 2, 2, 22]).prop_map(|ink| Control::Csi(vec![ink], b'm')),
        1 => prop_oneof![Just(Control::SoftReset), Just(Control::Escape(b'c'))],
    ]
}

/// A character with its marks, and whether it is in dim ink. `None` where the one before it goes on.
type Cell = Option<(String, bool)>;

fn blank() -> Cell {
    Some((" ".to_owned(), false))
}

struct Second {
    height: usize,
    width: usize,
    /// Where terminals differ, this one does what tmux does, and otherwise what xterm does.
    tmux: bool,
    /// Something happened that terminals differ about.
    disputed: bool,
    /// The main screen and the alternate one, each with what it saved of the cursor and the ink.
    screens: [Vec<Vec<Cell>>; 2],
    saved: [(usize, usize, bool, bool); 2],
    shown: usize,
    row: usize,
    col: usize,
    /// The last column was written, and the cursor stands on it.
    full: bool,
    top: usize,
    bottom: usize,
    wraps: bool,
    inserts: bool,
    dim: bool,
    /// The last character with columns of its own, for `CSI b`, and its width.
    last: Option<(&'static str, usize)>,
    /// Text came last. A mark after it joins it.
    joins: bool,
}

impl Second {
    fn blank(height: usize, width: usize, tmux: bool) -> Self {
        Self {
            height,
            width,
            tmux,
            disputed: false,
            screens: [(); 2].map(|()| vec![vec![blank(); width]; height]),
            saved: [(0, 0, false, false); 2],
            shown: 0,
            row: 0,
            col: 0,
            full: false,
            top: 0,
            bottom: height - 1,
            wraps: true,
            inserts: false,
            dim: false,
            last: None,
            joins: false,
        }
    }

    fn rows(&mut self) -> &mut Vec<Vec<Cell>> {
        &mut self.screens[self.shown]
    }

    /// The text of a row, without the blanks at its end.
    fn line(&self, row: usize) -> String {
        let text: String = self.screens[self.shown][row]
            .iter()
            .flatten()
            .map(|(text, _)| &**text)
            .collect();
        text.trim_end_matches(' ').to_owned()
    }

    /// Takes a row out and puts a blank one in, `times` times.
    fn shift(&mut self, times: usize, out: usize, back: usize) {
        for _ in 0..times.min(self.height) {
            let blank = vec![blank(); self.width];
            self.rows().remove(out);
            self.rows().insert(back, blank);
        }
    }

    fn down(&mut self) {
        self.full = false;
        if self.row == self.bottom {
            self.shift(1, self.top, self.bottom);
        } else if self.row + 1 < self.height {
            self.row += 1;
        }
    }

    /// Whether the character before column `at` goes on in it.
    fn goes_on(&mut self, row: usize, at: usize) -> bool {
        matches!(self.rows()[row].get(at), Some(None))
    }

    /// Blanks a character that goes on at `at`.
    fn halve(&mut self, row: usize, at: usize) {
        if self.goes_on(row, at) {
            self.rows()[row][at - 1..=at].fill(blank());
        }
    }

    fn erase(&mut self, row: usize, cells: Range<usize>) {
        if self.goes_on(row, cells.start) || self.goes_on(row, cells.end) {
            self.disputed = true;
            self.halve(row, cells.end);
            if !self.tmux {
                self.halve(row, cells.start);
            }
        }
        self.rows()[row][cells].fill(blank());
    }

    fn insert(&mut self, n: usize) {
        let (row, col, width) = (self.row, self.col, self.width);
        self.disputed |= self.goes_on(row, col);
        self.halve(row, col);
        self.erase(row, width - n..width);
        self.rows()[row][col..].rotate_right(n);
    }

    fn text(&mut self, text: &'static str, width: usize) {
        let joins = std::mem::replace(&mut self.joins, true);
        self.disputed |= text != MARK && DISPUTED.iter().any(|(disputed, _)| *disputed == text);
        if width == 0 {
            if joins {
                let row = self.row;
                let mut col = self.col - usize::from(!self.full);
                while self.goes_on(row, col) {
                    col -= 1;
                }
                if let Some((cell, _)) = &mut self.rows()[row][col] {
                    cell.push_str(text);
                }
            } else {
                self.disputed = true;
                self.joins = false;
            }
            return;
        }
        // The first character comes alone, and the others can make it wider.
        let grows = width == 2 && text.starts_with(['❤', '1']);
        let first = text.chars().next().map_or(0, char::len_utf8);
        if text != "\u{ad}" {
            self.last = Some((&text[..first], if grows { 1 } else { width }));
        }
        self.disputed |= grows && self.inserts;
        let room = self.width - self.col - usize::from(self.full);
        if width > room {
            self.disputed |= width == 2 && (!self.wraps || (grows && room == 1));
            if self.wraps {
                if room == 1 {
                    let (row, col) = (self.row, self.col);
                    self.disputed |= self.rows()[row][col] != blank();
                    if !self.tmux {
                        self.rows()[row][col] = blank();
                    }
                }
                self.col = 0;
                self.down();
            } else if self.tmux && width == 2 {
                return;
            } else {
                self.col = self.width - width;
            }
        }
        if self.inserts {
            self.insert(width);
        }
        let (row, col) = (self.row, self.col);
        self.halve(row, col);
        self.halve(row, col + width);
        self.rows()[row][col] = Some((text.to_owned(), self.dim));
        if width == 2 {
            self.rows()[row][col + 1] = None;
        }
        self.full = col + width == self.width;
        self.col = col + width - usize::from(self.full);
    }

    fn save(&mut self) {
        self.saved[self.shown] = (self.row, self.col, self.full, self.dim);
    }

    fn restore(&mut self) {
        (self.row, self.col, self.full, self.dim) = self.saved[self.shown];
    }

    fn show(&mut self, screen: usize) {
        self.full &= self.shown == screen;
        self.shown = screen;
    }

    fn clear(&mut self) {
        self.rows().iter_mut().for_each(|row| row.fill(blank()));
    }

    fn mode(&mut self, mode: u16, on: bool) {
        match (mode, on) {
            (7, _) => self.wraps = on,
            (47, _) => self.show(usize::from(on)),
            (1047, false) if self.shown == 1 => {
                self.clear();
                self.show(0);
            }
            (1047, _) => self.show(usize::from(on)),
            (1048, true) => self.save(),
            (1048, false) => self.restore(),
            (1049, _) if self.shown == usize::from(on) => {}
            (1049, true) => {
                self.save();
                self.show(1);
                self.clear();
            }
            (1049, false) => {
                self.show(0);
                self.restore();
            }
            _ => {}
        }
    }

    fn soft_reset(&mut self) {
        self.saved[self.shown] = (0, 0, false, false);
        (self.top, self.bottom) = (0, self.height - 1);
        (self.wraps, self.inserts, self.dim) = (true, false, false);
    }

    fn csi(&mut self, numbers: &[u16], last: u8) {
        let number = |at: usize| numbers.get(at).map_or(0, |n| usize::from(*n));
        let n = number(0).max(1);
        let (row, col) = (self.row, self.col);
        let (height, width) = (self.height, self.width);
        if !b"JKSTbhlmrsu".contains(&last) {
            self.full = false;
        }
        match last {
            b'A' | b'F' => {
                for _ in 0..n.min(height) {
                    self.row -= usize::from(self.row != 0 && self.row != self.top);
                }
            }
            b'B' | b'E' | b'e' => {
                for _ in 0..n.min(height) {
                    self.row += usize::from(self.row + 1 != height && self.row != self.bottom);
                }
            }
            b'C' | b'a' => self.col = (col + n).min(width - 1),
            b'D' => self.col = col - n.min(col),
            b'G' | b'`' => self.col = n.min(width) - 1,
            b'd' => self.row = n.min(height) - 1,
            b'H' | b'f' => {
                self.row = n.min(height) - 1;
                self.col = number(1).clamp(1, width) - 1;
            }
            b'I' => {
                for _ in 0..n.min(width) {
                    self.tab();
                }
            }
            b'Z' => {
                for _ in 0..n.min(width) {
                    while self.col > 0 {
                        self.col -= 1;
                        if self.col.is_multiple_of(8) {
                            break;
                        }
                    }
                }
            }
            b'J' | b'K' => {
                let whole = last == b'J';
                for y in 0..height {
                    let cells = match number(0) {
                        0 if y == row => col..width,
                        1 if y == row => 0..col + 1,
                        0 if whole && y > row => 0..width,
                        1 if whole && y < row => 0..width,
                        2 if whole || y == row => 0..width,
                        _ => continue,
                    };
                    self.erase(y, cells);
                }
            }
            b'X' | b'P' => {
                let n = n.min(width - col);
                self.erase(row, col..col + n);
                if last == b'P' {
                    self.rows()[row][col..].rotate_left(n);
                }
            }
            b'@' => self.insert(n.min(width - col)),
            b'L' | b'M' if (self.top..=self.bottom).contains(&row) => {
                self.disputed |= col > 0;
                if !self.tmux {
                    self.col = 0;
                }
                let bottom = self.bottom;
                let (out, back) = if last == b'L' {
                    (bottom, row)
                } else {
                    (row, bottom)
                };
                self.shift(n, out, back);
            }
            b'S' => self.shift(n, self.top, self.bottom),
            b'T' if numbers.len() < 2 => self.shift(n, self.bottom, self.top),
            b'r' => {
                let end = if number(1) == 0 {
                    height
                } else {
                    number(1).min(height)
                };
                if n < end {
                    (self.top, self.bottom) = (n - 1, end - 1);
                    (self.row, self.col, self.full) = (0, 0, false);
                }
            }
            b's' if numbers.is_empty() => self.save(),
            b'u' => self.restore(),
            b'h' | b'l' if number(0) == 4 => self.inserts = last == b'h',
            b'm' => {
                let numbers = if numbers.is_empty() {
                    &[0][..]
                } else {
                    numbers
                };
                for number in numbers {
                    self.dim = *number == 2 || (self.dim && ![0, 22].contains(number));
                }
            }
            b'b' => {
                if let Some((text, columns)) = self.last {
                    let room = width - col - usize::from(self.full);
                    self.disputed |= n > room;
                    let most = if self.tmux { room } else { height * width };
                    for _ in 0..n.min(most) {
                        self.text(text, columns);
                    }
                }
            }
            _ => {}
        }
        if matches!(last, b'E' | b'F') {
            self.col = 0;
        }
    }

    fn tab(&mut self) {
        self.full = false;
        while self.col + 1 < self.width {
            self.col += 1;
            if self.col.is_multiple_of(8) {
                break;
            }
        }
    }

    fn apply(&mut self, control: &Control) {
        if !matches!(control, Control::Text(..)) {
            self.joins = false;
        }
        match control {
            Control::Text(text, width) => self.text(text, *width),
            Control::Byte(b'\r') => (self.col, self.full) = (0, false),
            Control::Byte(b'\n') | Control::Escape(b'D') => self.down(),
            Control::Byte(b'\t') => self.tab(),
            Control::Byte(_) => (self.col, self.full) = (self.col.max(1) - 1, false),
            Control::Escape(b'7') => self.save(),
            Control::Escape(b'8') => self.restore(),
            Control::Escape(b'E') => {
                self.col = 0;
                self.down();
            }
            Control::Escape(b'M') if self.row == self.top => {
                self.full = false;
                self.shift(1, self.bottom, self.top);
            }
            Control::Escape(b'M') => {
                self.full = false;
                self.row = self.row.max(1) - 1;
            }
            Control::Escape(_) => {
                let (last, disputed) = (self.last, self.disputed);
                *self = Self::blank(self.height, self.width, self.tmux);
                (self.last, self.disputed) = (last, disputed);
            }
            Control::Csi(numbers, last) => self.csi(numbers, *last),
            Control::Mode(mode, on) => self.mode(*mode, *on),
            Control::SoftReset => self.soft_reset(),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(60_000))]

    /// Both models show the same after every control, however the bytes arrive. Only a row
    /// that is marked can differ, and none is marked before something happens that terminals
    /// differ about. A picture that changed has a new epoch, and a row with text from before
    /// the new width stays marked wherever it moves to.
    // [terminal.safe]
    #[test]
    fn rows_and_characters_move_as_in_a_second_model(
        height in 1usize..=7,
        width in 2usize..=19,
        tmux in any::<bool>(),
        controls in prop_oneof![
            prop::collection::vec(control(TEXTS.to_vec()), 0..=60),
            prop::collection::vec(control([&TEXTS[..], &DISPUTED].concat()), 0..=60),
        ],
        chunks in prop::collection::vec(1usize..=7, 1..=8),
    ) {
        let mut screen = VtScreen::new(height, width - 1, 3);
        screen.feed(OLD.to_string().repeat(height * (width - 1)).as_bytes());
        screen.resize(height, width);
        screen.feed(b"\x1b[Ha");
        let mut whole = screen.clone();
        let mut second = Second::blank(height, width, tmux);
        for row in second.rows() {
            row[..width - 1].fill(Some((OLD.to_string(), false)));
        }
        second.text("a", 1);

        let mut stream = Vec::new();
        for control in &controls {
            let bytes = control.bytes();
            let before = (screen.visible_lines(), screen.screen_epoch);
            screen.feed(&bytes);
            second.apply(control);
            stream.extend(bytes);
            let lines = screen.visible_lines();
            for (row, (state, cells)) in screen.states.iter().zip(&screen.grid).enumerate() {
                prop_assert!(state.stale || !cells.contains(&OLD), "{:?}", control);
                prop_assert!(!state.uneven || second.disputed, "{:?}", control);
                if state.uneven {
                    continue;
                }
                prop_assert_eq!(&lines[row], &second.line(row), "{:?}", control);
                // The screen may not know of dim ink, but never takes a letter in other ink for a dim
                // one. A blank is no letter, also with a mark on it.
                let mut dim = second.screens[second.shown][row][state.dim()].iter().flatten();
                prop_assert!(dim.all(|(text, dim)| text.starts_with(' ') || *dim), "{:?}", control);
                let goes_on = |col: usize| second.screens[second.shown][row][col].is_none();
                for (col, cell) in cells.iter().enumerate() {
                    prop_assert_eq!(*cell == WIDE_END, goes_on(col), "{:?}", control);
                }
            }
            if !second.disputed {
                prop_assert_eq!((screen.drift, screen.lost), (0, false), "{:?}", control);
            }
            if !screen.lost {
                prop_assert_eq!(screen.cursor_row, second.row, "{:?}", control);
                if screen.drift == 0 {
                    let cursor = (screen.cursor_col, screen.wrap_pending);
                    prop_assert_eq!(cursor, (second.col, second.full), "{:?}", control);
                }
            }
            prop_assert!(lines == before.0 || screen.screen_epoch > before.1);
        }
        let mut chunks = chunks.iter().cycle();
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let (chunk, next) = rest.split_at(rest.len().min(*chunks.next().unwrap()));
            whole.feed(chunk);
            rest = next;
        }
        prop_assert_eq!(whole, screen);
    }
}
