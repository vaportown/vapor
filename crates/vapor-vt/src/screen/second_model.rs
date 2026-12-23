// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A second model of a terminal, to hold [`VtScreen`] against. It has no parser and is slow:
//! a control is a value, and rows and characters move one at a time.

use super::VtScreen;
use proptest::prelude::*;

/// Drawn before the test begins, for another width. No control draws it again.
const OLD: char = '#';

#[derive(Clone, Debug)]
enum Control {
    Text(char),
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
            Self::Text(ch) => ch.to_string().into_bytes(),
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

fn control() -> impl Strategy<Value = Control> {
    use prop::sample::select;
    let number = prop_oneof![12 => 0u16..=9, 1 => Just(300u16)];
    prop_oneof![
        8 => select(vec!['a', 'b', ' ', '─']).prop_map(Control::Text),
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

/// What stands in a cell, and whether it is in dim ink.
type Cell = (char, bool);
const BLANK: Cell = (' ', false);

struct Second {
    height: usize,
    width: usize,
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
    last: Option<char>,
}

impl Second {
    fn blank(height: usize, width: usize) -> Self {
        Self {
            height,
            width,
            screens: [(); 2].map(|()| vec![vec![BLANK; width]; height]),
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
        }
    }

    fn rows(&mut self) -> &mut Vec<Vec<Cell>> {
        &mut self.screens[self.shown]
    }

    /// Takes a row out and puts a blank one in, `times` times.
    fn shift(&mut self, times: usize, out: usize, back: usize) {
        for _ in 0..times.min(self.height) {
            let blank = vec![BLANK; self.width];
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

    fn text(&mut self, ch: char) {
        if self.full && self.wraps {
            self.col = 0;
            self.down();
        }
        let (row, col, width, inserts) = (self.row, self.col, self.width, self.inserts);
        let cell = (ch, self.dim);
        let cells = &mut self.rows()[row];
        if inserts {
            cells.insert(col, cell);
            cells.truncate(width);
        } else {
            cells[col] = cell;
        }
        self.full = col + 1 == width;
        self.col += usize::from(!self.full);
        self.last = Some(ch);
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
        self.rows().iter_mut().for_each(|row| row.fill(BLANK));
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
                let mode = number(0);
                for (y, cells) in self.rows().iter_mut().enumerate() {
                    for (x, cell) in cells.iter_mut().enumerate() {
                        let erased = (last == b'J' || y == row)
                            && match mode {
                                0 => (y, x) >= (row, col),
                                1 => (y, x) <= (row, col),
                                2 => true,
                                3 => last == b'J',
                                _ => false,
                            };
                        if erased {
                            *cell = BLANK;
                        }
                    }
                }
            }
            b'X' | b'P' | b'@' => {
                let cells = &mut self.rows()[row];
                for at in 0..n.min(width - col) {
                    match last {
                        b'X' => cells[col + at] = BLANK,
                        b'P' => {
                            cells.remove(col);
                            cells.push(BLANK);
                        }
                        _ => {
                            cells.insert(col, BLANK);
                            cells.pop();
                        }
                    }
                }
            }
            b'L' | b'M' if (self.top..=self.bottom).contains(&row) => {
                self.col = 0;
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
                if let Some(ch) = self.last {
                    for _ in 0..n.min(height * width) {
                        self.text(ch);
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
        match control {
            Control::Text(ch) => self.text(*ch),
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
                let last = self.last;
                *self = Self::blank(self.height, self.width);
                self.last = last;
            }
            Control::Csi(numbers, last) => self.csi(numbers, *last),
            Control::Mode(mode, on) => self.mode(*mode, *on),
            Control::SoftReset => self.soft_reset(),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Both models show the same after every control, however the bytes arrive. A picture
    /// that changed has a new epoch, and a row with text from before the new width stays
    /// marked wherever it moves to.
    // [terminal.safe]
    #[test]
    fn rows_and_characters_move_as_in_a_second_model(
        height in 1usize..=7,
        width in 2usize..=19,
        controls in prop::collection::vec(control(), 0..=60),
        chunks in prop::collection::vec(1usize..=7, 1..=8),
    ) {
        let mut screen = VtScreen::new(height, width - 1, 3);
        screen.feed(OLD.to_string().repeat(height * (width - 1)).as_bytes());
        screen.resize(height, width);
        screen.feed(b"\x1b[Ha");
        let mut whole = screen.clone();
        let mut second = Second::blank(height, width);
        for row in second.rows() {
            row[..width - 1].fill((OLD, false));
        }
        second.text('a');

        let mut stream = Vec::new();
        for control in &controls {
            let bytes = control.bytes();
            let before = (screen.grid.clone(), screen.screen_epoch);
            screen.feed(&bytes);
            second.apply(control);
            stream.extend(bytes);
            let letters = |row: &Vec<Cell>| row.iter().map(|cell| cell.0).collect();
            let drawn: Vec<Vec<char>> = second.rows().iter().map(letters).collect();
            prop_assert_eq!(&screen.grid, &drawn, "{:?}", control);
            let cursor = (second.row, second.col, second.full);
            prop_assert_eq!(
                (screen.cursor_row, screen.cursor_col, screen.wrap_pending),
                cursor,
                "{:?}", control
            );
            prop_assert!(screen.grid == before.0 || screen.screen_epoch > before.1);
            for (y, (row, state)) in screen.grid.iter().zip(&screen.states).enumerate() {
                prop_assert!(state.stale || !row.contains(&OLD), "{:?}", control);
                // The screen may not know of dim ink, but never calls other ink dim.
                let drawn = &second.rows()[y][state.dim.0..state.dim.1];
                prop_assert!(drawn.iter().all(|cell| cell.0 == ' ' || cell.1), "{:?}", control);
            }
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
