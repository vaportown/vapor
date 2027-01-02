// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The cells on screen, and the bytes that turn one frame into the next.

use crate::theme::{Look, Paint, Rgb};
use crate::view::{CellWidth, letters};
use std::fmt::Write;
use std::ops::Range;

/// Text that is safe to print: no control characters, none that reorder the letters around
/// them, and none that a terminal reads as the place of a picture. Titles and questions come
/// from agents, so nothing else may reach the terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Safe(String);

impl Safe {
    pub fn new(text: &str) -> Self {
        if crate::view::plain_cells(text) {
            return Self(text.to_owned());
        }
        Self(
            text.chars()
                .filter_map(|c| match c {
                    '\n' | '\t' => Some(' '),
                    c if c.is_control() => None,
                    // Marks and overrides for the direction of writing, and invisible letters.
                    '\u{61c}'
                    | '\u{200b}'
                    | '\u{200e}'
                    | '\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
                    | '\u{fff9}'..='\u{fffb}'
                    | '\u{10eeee}' => None,
                    c => Some(c),
                })
                .collect(),
        )
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn width(&self) -> usize {
        self.0.width()
    }

    /// The text in at most `width` cells, with an ellipsis when some of it is missing.
    #[must_use]
    pub fn cut(&self, width: usize) -> Self {
        Self(crate::view::cut(&self.0, width))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Glyph {
    One(char),
    /// A letter made of several code points, such as a flag or an accented letter.
    Many(Box<str>),
    /// Covered by the wide letter to its left.
    Tail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell {
    glyph: Glyph,
    look: Look,
}

const BLANK: Cell = Cell {
    glyph: Glyph::One(' '),
    look: Look {
        ink: None,
        paper: None,
        bold: false,
        faint: false,
        italic: false,
        underline: false,
        strike: false,
        swap: false,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grid {
    cols: u16,
    cells: Vec<Cell>,
}

impl Grid {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            cells: vec![BLANK; usize::from(cols) * usize::from(rows)],
        }
    }

    fn rows(&self) -> impl Iterator<Item = &[Cell]> {
        self.cells.chunks(usize::from(self.cols).max(1))
    }

    /// Empties these cells of a row, on another paper.
    pub fn fill(&mut self, cells: Range<u16>, y: u16, look: Look) {
        let start = usize::from(y) * usize::from(self.cols);
        let end = usize::from(cells.end.min(self.cols));
        let cells = start + usize::from(cells.start)..start + end;
        if let Some(cells) = self.cells.get_mut(cells) {
            cells.fill(Cell { look, ..BLANK });
        }
    }

    /// [screen.rows] A scroll indicator sits on the row's paper. It yields
    /// to text, including the second cell of a wide character.
    pub(crate) fn thumb(&mut self, x: u16, y: u16, look: Look) {
        let index = usize::from(y) * usize::from(self.cols) + usize::from(x);
        if x < self.cols
            && let Some(cell) = self.cells.get_mut(index)
            && cell.glyph == Glyph::One(' ')
        {
            cell.glyph = Glyph::One('▕');
            cell.look = Look {
                paper: cell.look.paper,
                ..look
            };
        }
    }

    /// Writes from cell `x` of row `y`, and stops at the right edge.
    pub fn put(&mut self, x: u16, y: u16, text: &Safe, look: Look) {
        self.write(x, y, 0..self.cols, text, look);
    }

    /// Only whole letters that fit in these cells can be drawn.
    pub(crate) fn put_in(&mut self, cells: Range<u16>, y: u16, text: &Safe, look: Look) {
        self.write(cells.start, y, cells, text, look);
    }

    fn write(&mut self, x: u16, y: u16, cells: Range<u16>, text: &Safe, look: Look) {
        let cols = usize::from(self.cols);
        let start = usize::from(y) * cols;
        let Some(row) = self.cells.get_mut(start..start + cols) else {
            return;
        };
        let mut x = usize::from(x);
        let mut end = usize::from(cells.end.min(self.cols));
        // A wide letter that straddles an edge belongs to the neighbor.
        while end > x && end < cols && row[end].glyph == Glyph::Tail {
            end -= 1;
        }
        for (letter, width) in letters(&text.0) {
            if width == 0 {
                continue;
            }
            if x + width > end {
                break;
            }
            let mut points = letter.chars();
            let glyph = match (points.next(), points.next()) {
                (Some(c), None) => Glyph::One(c),
                _ => Glyph::Many(letter.into()),
            };
            // Half of a wide letter can't stay.
            let mut head = x;
            while head > 0 && row[head].glyph == Glyph::Tail {
                head -= 1;
            }
            if head < usize::from(cells.start) {
                break;
            }
            row[head..x].fill(BLANK);
            for tail in row[x + width..].iter_mut() {
                if tail.glyph != Glyph::Tail {
                    break;
                }
                *tail = BLANK;
            }
            row[x] = Cell { glyph, look };
            for tail in &mut row[x + 1..x + width] {
                *tail = Cell {
                    glyph: Glyph::Tail,
                    look,
                };
            }
            x += width;
        }
    }

    /// Adds the bytes that turn `old`, which has the same size, into this. It adds nothing
    /// when they are the same.
    pub fn changes(&self, old: &Self, out: &mut String) {
        self.redraw(old, out, cfg!(feature = "desktop"));
    }

    fn redraw(&self, old: &Self, out: &mut String, _blood: bool) {
        let mut pen = Pen::default();
        #[cfg(feature = "desktop")]
        let mut facts = Vec::with_capacity(usize::from(self.cols));
        for (y, (row, before)) in self.rows().zip(old.rows()).enumerate() {
            #[cfg(feature = "desktop")]
            if _blood {
                // No text crosses the boundary. Blood plans the dirty cells
                // and trailing erase. Pen alone emits terminal escapes.
                facts.clear();
                facts.extend(row.iter().zip(before).map(|(a, b)| {
                    let many =
                        matches!(a.glyph, Glyph::Many(_)) || matches!(b.glyph, Glyph::Many(_));
                    u8::from(a != b)
                        | u8::from(*a != BLANK) << 1
                        | u8::from(*b != BLANK) << 2
                        | u8::from(many) << 3
                }));
                if let Some((ink, erase)) = vapor_core::presentation::paint(&mut facts) {
                    for (x, &write) in ink.iter().enumerate() {
                        if write == 1 {
                            pen.write((x, y), &row[x], out);
                        }
                    }
                    if erase {
                        pen.go((ink.len(), y), out);
                        pen.dip(Look::default(), out);
                        out.push_str("\x1b[K");
                    }
                    continue;
                }
            }
            // The empty end of a row is erased in one go.
            let end = row.iter().rposition(|c| *c != BLANK).map_or(0, |x| x + 1);
            // Terminals disagree about the width of a letter made of several code points, so
            // what follows one that came or went is written again.
            let mut again = false;
            for (x, (new, old)) in row.iter().zip(before).enumerate().take(end) {
                if new != old || again {
                    again |= [new, old].iter().any(|c| matches!(c.glyph, Glyph::Many(_)));
                    pen.write((x, y), new, out);
                }
            }
            let rest = &before[end..];
            if rest.iter().any(|c| *c != BLANK) || (again && !rest.is_empty()) {
                pen.go((end, y), out);
                pen.dip(Look::default(), out);
                out.push_str("\x1b[K");
            }
        }
        pen.dip(Look::default(), out);
    }

    fn place(&self, (x, y): (u16, u16)) -> usize {
        usize::from(y) * usize::from(self.cols) + usize::from(x)
    }

    /// Puts another sign into this cell, which keeps its look.
    pub fn turn(&mut self, at: (u16, u16), sign: char) -> bool {
        let at = self.place(at);
        let Some(cell) = self.cells.get_mut(at) else {
            return false;
        };
        let next = Glyph::One(sign);
        let changed = cell.glyph != next;
        cell.glyph = next;
        changed
    }

    /// Gives this cell another look. Its letter stays the same.
    pub(crate) fn dress(&mut self, at: (u16, u16), look: Look) {
        let at = self.place(at);
        if let Some(cell) = self.cells.get_mut(at) {
            cell.look = look;
        }
    }

    /// Puts another paper behind this cell. Its letter, color, and weight stay the same.
    pub(crate) fn shade(&mut self, at: (u16, u16), paper: Option<Paint>) -> bool {
        let at = self.place(at);
        let Some(cell) = self.cells.get_mut(at) else {
            return false;
        };
        let changed = cell.look.paper != paper;
        cell.look.paper = paper;
        changed
    }

    /// Draws a cursor into this cell, for rows where the terminal's own one stands elsewhere.
    pub(crate) fn point(&mut self, at: (u16, u16)) {
        let at = self.place(at);
        if let Some(cell) = self.cells.get_mut(at) {
            cell.look = Look {
                swap: true,
                ..Look::default()
            };
        }
    }

    /// Adds the bytes for these cells, and for nothing else.
    pub fn only(&self, cells: &[(u16, u16)], out: &mut String) {
        let mut pen = Pen::default();
        for &(x, y) in cells {
            if let Some(cell) = self.cells.get(self.place((x, y))) {
                pen.write((x.into(), y.into()), cell, out);
            }
        }
        pen.dip(Look::default(), out);
    }

    /// One row by itself, for somebody else to place. It starts in the first column of a row
    /// whose cells are empty, with the terminal's own look, and leaves that look behind.
    pub fn row(&self, y: u16) -> String {
        let mut out = String::new();
        let row = self.rows().nth(y.into()).unwrap_or_default();
        let end = row.iter().rposition(|c| *c != BLANK).map_or(0, |x| x + 1);
        let (mut look, mut at) = (Look::default(), Some(0));
        for (x, cell) in row[..end].iter().enumerate() {
            if cell.glyph == Glyph::Tail {
                continue;
            }
            if at != Some(x) {
                let _ = write!(out, "\x1b[{}G", x + 1);
            }
            if look != cell.look {
                look = cell.look;
                sgr(look, &mut out);
            }
            // As in `Pen::write`, only plain letters are trusted to move the cursor by one.
            at = match &cell.glyph {
                Glyph::One(c) => {
                    out.push(*c);
                    (c.is_ascii() || matches!(c, '─' | '━')).then_some(x + 1)
                }
                Glyph::Many(text) => {
                    out.push_str(text);
                    None
                }
                Glyph::Tail => None,
            };
        }
        if look != Look::default() {
            sgr(Look::default(), &mut out);
        }
        out
    }

    /// Repeats what stands before this cell up to the end of its row.
    pub(crate) fn extend(&mut self, x: u16, y: u16) {
        let row = usize::from(y) * usize::from(self.cols);
        let (from, end) = (row + usize::from(x), row + usize::from(self.cols));
        if x > 0 && from <= end && end <= self.cells.len() {
            let last = self.cells[from - 1].clone();
            self.cells[from..end].fill(last);
        }
    }

    /// The words on screen, without the spaces at the end of each row.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for row in self.rows() {
            let start = out.len();
            for cell in row {
                match &cell.glyph {
                    Glyph::One(c) => out.push(*c),
                    Glyph::Many(text) => out.push_str(text),
                    Glyph::Tail => {}
                }
            }
            out.truncate(start + out[start..].trim_end().len());
            out.push('\n');
        }
        out
    }

    /// The cells that look the same, joined.
    pub fn runs(&self) -> Vec<Run> {
        let mut out: Vec<Run> = Vec::new();
        for (y, row) in self.rows().enumerate() {
            for (x, cell) in row.iter().enumerate() {
                let (x, y) = (x as u16, y as u16);
                if !matches!(out.last(), Some(run) if run.y == y && run.look == cell.look) {
                    out.push(Run {
                        x,
                        y,
                        width: 0,
                        text: String::new(),
                        look: cell.look,
                    });
                }
                if let Some(run) = out.last_mut() {
                    match &cell.glyph {
                        Glyph::One(c) => run.text.push(*c),
                        Glyph::Many(text) => run.text.push_str(text),
                        Glyph::Tail => {}
                    }
                    run.width += 1;
                }
            }
        }
        out
    }
}

/// Cells of one row that look the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub text: String,
    pub look: Look,
}

/// Where the terminal writes next, and how.
#[derive(Default)]
struct Pen {
    at: Option<(usize, usize)>,
    /// The sign of a line that was just written, and the cell where it can go on.
    line: Option<((usize, usize), char)>,
    look: Look,
}

impl Pen {
    fn go(&mut self, to: (usize, usize), out: &mut String) {
        if self.at != Some(to) {
            let _ = write!(out, "\x1b[{};{}H", to.1 + 1, to.0 + 1);
            self.at = Some(to);
        }
    }

    fn dip(&mut self, look: Look, out: &mut String) {
        if self.look != look {
            sgr(look, out);
            self.look = look;
        }
    }

    fn write(&mut self, to: (usize, usize), cell: &Cell, out: &mut String) {
        if cell.glyph == Glyph::Tail {
            return;
        }
        // A line can be as long as the screen is wide. A place for each of its cells would be
        // most of what a new frame costs, so only what comes after the line gets one.
        let goes_on = matches!(cell.glyph, Glyph::One(c) if self.line == Some((to, c)));
        if !goes_on {
            self.go(to, out);
        }
        self.dip(cell.look, out);
        self.line = None;
        match &cell.glyph {
            Glyph::One(c) => {
                out.push(*c);
                let next = (to.0 + 1, to.1);
                // Terminals disagree about how far a rare letter moves the cursor, so only
                // plain ones are trusted to move it by one.
                self.at = c.is_ascii().then_some(next);
                self.line = matches!(c, '─' | '━').then_some((next, *c));
            }
            Glyph::Many(text) => {
                out.push_str(text);
                self.at = None;
            }
            Glyph::Tail => {}
        }
    }
}

/// The command that makes the terminal write like this. It starts from the terminal's own
/// look each time, so nothing carries over.
pub fn sgr(look: Look, out: &mut String) {
    out.push_str("\x1b[0");
    for (on, code) in [
        (look.bold, ";1"),
        (look.faint, ";2"),
        (look.italic, ";3"),
        (look.underline, ";4"),
        (look.swap, ";7"),
        (look.strike, ";9"),
    ] {
        if on {
            out.push_str(code);
        }
    }
    for (paint, layer) in [(look.ink, 38), (look.paper, 48)] {
        let _ = match paint {
            Some(Paint::Rgb(Rgb([r, g, b]))) => write!(out, ";{layer};2;{r};{g};{b}"),
            Some(Paint::Index(n)) => write!(out, ";{layer};5;{n}"),
            None => Ok(()),
        };
    }
    out.push('m');
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A small terminal that understands what [`Grid::changes`] writes, and nothing more.
    pub(crate) fn play(grid: &mut Grid, bytes: &str) {
        let (mut x, mut y, mut look) = (0_usize, 0_usize, Look::default());
        let mut rest = bytes;
        while !rest.is_empty() {
            if let Some(tail) = rest.strip_prefix("\x1b[") {
                let end = tail.find(|c: char| c.is_ascii_alphabetic()).unwrap();
                let numbers = &tail[..end];
                match &tail[end..=end] {
                    "H" => {
                        let (row, col) = numbers.split_once(';').unwrap();
                        (x, y) = (
                            col.parse::<usize>().unwrap() - 1,
                            row.parse::<usize>().unwrap() - 1,
                        );
                    }
                    "K" => {
                        let cols = usize::from(grid.cols);
                        for cell in &mut grid.cells[y * cols + x..(y + 1) * cols] {
                            *cell = BLANK;
                        }
                    }
                    "m" => look = parse_look(numbers),
                    other => panic!("unknown sequence {other:?}"),
                }
                rest = &tail[end + 1..];
                continue;
            }
            let (letter, width) = letters(rest).next().unwrap();
            assert!(!letter.chars().any(char::is_control), "{bytes:?}");
            grid.put(x as u16, y as u16, &Safe(letter.into()), look);
            x += width;
            rest = &rest[letter.len()..];
        }
    }

    fn parse_look(numbers: &str) -> Look {
        let mut look = Look::default();
        let mut codes = numbers.split(';').map(|n| n.parse::<u16>().unwrap());
        while let Some(code) = codes.next() {
            match code {
                0 => look = Look::default(),
                1 => look.bold = true,
                2 => look.faint = true,
                3 => look.italic = true,
                4 => look.underline = true,
                7 => look.swap = true,
                9 => look.strike = true,
                38 | 48 => {
                    let paint = if codes.next() == Some(5) {
                        Paint::Index(codes.next().unwrap() as u8)
                    } else {
                        let mut part = || codes.next().unwrap() as u8;
                        Paint::Rgb(Rgb([part(), part(), part()]))
                    };
                    if code == 38 {
                        look.ink = Some(paint);
                    } else {
                        look.paper = Some(paint);
                    }
                }
                other => panic!("unknown code {other}"),
            }
        }
        look
    }

    #[test]
    fn hostile_text_loses_its_controls_and_keeps_its_letters() {
        for byte in 0u8..=127 {
            let c = char::from(byte);
            let title = format!("a{c}b");
            let expected = match c {
                '\n' | '\t' => "a b",
                _ if c.is_control() => "ab",
                _ => &title,
            };
            assert_eq!(Safe::new(&title).as_str(), expected);
        }
        let title = "Fix\x1b]52;c;aGk=\x07 the\u{202e} upload\ntest\u{10eeee}\u{9b}2J";
        assert_eq!(Safe::new(title).as_str(), "Fix]52;c;aGk= the upload test2J");
        assert_eq!(Safe::new("👩‍🚀 é 🇧🇷").as_str(), "👩‍🚀 é 🇧🇷");
    }

    #[test]
    fn clipping_preserves_neighbors_on_both_sides() {
        let mut grid = Grid::new(6, 1);
        let look = Look::default();
        grid.put(0, 0, &Safe::new("鍵ab鍵"), look);
        grid.put_in(1..2, 0, &Safe::new("x"), look);
        grid.put_in(2..5, 0, &Safe::new("xyz"), look);
        assert_eq!(grid.text(), "鍵xy鍵\n");
    }

    #[test]
    fn a_change_of_one_letter_writes_one_letter() {
        let mut old = Grid::new(20, 3);
        old.put(2, 1, &Safe::new("9 working / 3 done"), Look::default());
        let mut new = Grid::new(20, 3);
        new.put(2, 1, &Safe::new("8 working / 3 done"), Look::default());
        let mut out = String::new();
        new.changes(&old, &mut out);
        assert_eq!(out, "\x1b[2;3H8");
        out.clear();
        new.changes(&new.clone(), &mut out);
        assert_eq!(out, "", "nothing changed, so nothing is written");
        out.clear();
        Grid::new(20, 3).changes(&new, &mut out);
        assert_eq!(out, "\x1b[2;1H\x1b[K");
    }

    // [screen.fast]
    #[test]
    fn a_line_has_one_place_however_long_it_is() {
        let mut new = Grid::new(20, 1);
        new.put(0, 0, &Safe::new("──── ━━ a"), Look::default());
        let mut out = String::new();
        new.changes(&Grid::new(20, 1), &mut out);
        assert_eq!(out, "\x1b[1;1H────\x1b[1;6H━━\x1b[1;9Ha");
    }

    #[test]
    fn a_sign_that_turns_writes_its_own_cell_in_its_own_look() {
        let mut grid = Grid::new(20, 3);
        let green = Look {
            ink: Some(Paint::Index(2)),
            ..Look::default()
        };
        for y in 0..3 {
            grid.put(2, y, &Safe::new("●"), green);
            grid.put(4, y, &Safe::new("Fix it"), Look::default());
        }
        let mut shown = grid.clone();
        // The last one is below the screen.
        let cells = [(2, 0), (2, 2), (2, 3)];
        for at in cells {
            grid.turn(at, '⠙');
        }
        assert_eq!(grid.text(), "  ⠙ Fix it\n  ● Fix it\n  ⠙ Fix it\n");
        let mut bytes = String::new();
        grid.only(&cells, &mut bytes);
        assert_eq!(bytes, "\x1b[1;3H\x1b[0;38;5;2m⠙\x1b[3;3H⠙\x1b[0m");
        play(&mut shown, &bytes);
        assert_eq!(shown, grid);
    }

    #[test]
    fn a_letter_of_uncertain_width_takes_nothing_with_it() {
        let row = |text: &str| {
            let mut grid = Grid::new(20, 1);
            grid.put(0, 0, &Safe::new(text), Look::default());
            grid
        };
        let mut out = String::new();
        row("👩‍🚀 up").changes(&row("ab up"), &mut out);
        assert_eq!(out, "\x1b[1;1H👩‍🚀\x1b[1;3H up\x1b[K");
        out.clear();
        row("ab up").changes(&row("👩‍🚀 up"), &mut out);
        assert_eq!(out, "\x1b[1;1Hab up\x1b[K");
    }

    fn any_look() -> impl Strategy<Value = Look> {
        let paint = proptest::option::of(prop_oneof![
            any::<[u8; 3]>().prop_map(|c| Paint::Rgb(Rgb(c))),
            any::<u8>().prop_map(Paint::Index),
        ]);
        (paint.clone(), paint, any::<[bool; 6]>()).prop_map(
            |(ink, paper, [bold, faint, italic, underline, swap, strike])| Look {
                ink,
                paper,
                bold,
                faint,
                italic,
                underline,
                strike,
                swap,
            },
        )
    }

    fn any_grid() -> impl Strategy<Value = Grid> {
        let text = r"[a-z 鍵é─👩‍🚀]{0,14}";
        proptest::collection::vec((0_u16..13, 0_u16..5, text, any_look()), 0..8).prop_map(|puts| {
            let mut grid = Grid::new(12, 4);
            for (x, y, text, look) in puts {
                grid.put(x, y, &Safe::new(&text), look);
            }
            grid
        })
    }

    proptest! {
        #[test]
        fn the_changes_turn_one_frame_into_the_next(old in any_grid(), new in any_grid()) {
            let mut bytes = String::new();
            new.changes(&old, &mut bytes);
            #[cfg(feature = "desktop")]
            {
                let mut reference = String::new();
                new.redraw(&old,&mut reference,false);
                prop_assert_eq!(&bytes, &reference);
            }
            let mut screen = old;
            play(&mut screen, &bytes);
            prop_assert_eq!(screen.text(), new.text());
            prop_assert_eq!(screen.runs(), new.runs());
        }

        #[test]
        fn no_text_can_send_a_command(text in any::<String>()) {
            let safe = Safe::new(&text);
            prop_assert!(!safe.as_str().chars().any(char::is_control));
            let mut grid = Grid::new(30, 1);
            grid.put(0, 0, &safe, Look::default());
            let mut bytes = String::new();
            grid.changes(&Grid::new(30, 1), &mut bytes);
            let controls = bytes.contains(['\x07', '\u{9b}', '\u{9d}']);
            prop_assert!(!controls);
        }
    }
}
