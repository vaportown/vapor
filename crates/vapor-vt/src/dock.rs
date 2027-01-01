// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Rows at the end of a terminal that its client doesn't get.
//!
//! Vapor shows a question there while the client draws in the rows above, as if the terminal
//! ended with them. A scrolling region keeps the last rows in place, and what scrolls off the
//! top goes into the scrollback as before. Some controls reach past a region. [`Dock`] changes
//! those on their way to the terminal, or draws the last rows again right after them.
//!
//! Four things get through, and no recorded client does any of them. One that sets a smaller
//! region of its own, stands below it, and moves down from there reaches the last rows. One that
//! goes back twice to a cursor it saved once can find the place of another cursor, because a
//! terminal remembers one only. One that saves its cursor, goes to the alternate screen, and
//! comes back without it, after the terminal got another size there, can find an old line of the
//! last rows. One that asks the terminal itself for its size, or for a report of each new one,
//! hears of the last rows too.

#![allow(unexpected_cfgs)] // Kani sets cfg(kani) for the proof below.

use std::io::Write as _;

use crate::VtScreen;

/// Stands between a client and its terminal.
#[derive(Debug, Default)]
pub struct Dock {
    at: At,
    /// A sequence that has begun, or the first part of a string.
    begun: Vec<u8>,
    /// How many bytes of a character are still to come.
    rest: u8,
    client: Client,
    /// The terminal's rows and columns.
    size: (u16, u16),
    kept: Option<Kept>,
    /// Kitty images survive some text erases. The wrapper owns one image
    /// and the client can own any number of others on the same screen.
    icon: Option<u32>,
    shown_icon: Option<u32>,
    /// The first row with a line of these, on the main and on the alternate screen, or
    /// [`BELOW`]. A screen out of sight shows its old ones until the client goes back to it.
    drawn: [Option<u16>; 2],
    /// The client left that screen when there was only the room for them.
    blank: [bool; 2],
    /// The cursor may stand in the last rows, or old lines on this screen. The client has drawn
    /// this many rows below its cursor.
    room_due: Option<u16>,
    region_due: bool,
    lines_due: bool,
    /// The terminal knows that the person's keys go to these rows.
    turned: bool,
    /// The client's last character. It can ask the terminal to repeat it.
    letter: Vec<u8>,
    /// These rows were drawn after it, so the terminal would repeat one of theirs.
    drew: bool,
}

/// A row from the cursor's on. A terminal moves its rows when it gets another size, and nobody
/// knows how far.
const BELOW: u16 = 0;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum At {
    #[default]
    Text,
    Escape,
    /// After `ESC (`, `ESC #`, and the like, until the byte that ends it.
    Middle(u8),
    Csi,
    /// More of a sequence than any client sends. The terminal has the first part.
    Long,
    /// A string that ends with a bell or with `ESC \`.
    Osc,
    /// One that only `ESC \` ends. What has begun includes the letter after its Escape.
    Words,
    WordsEscape,
}

/// What the client has set and doesn't expect anybody else to change.
#[derive(Debug, Default)]
struct Client {
    alternate: bool,
    /// The main and the alternate screen each have one place for a cursor to go back to.
    saved: [bool; 2],
    link: bool,
    /// The first and the last row of its own region, where 0 stands for the end.
    margins: (u16, u16),
    origin: bool,
    hides_cursor: bool,
    brackets_pastes: bool,
    /// The terminal says in pixels where the pointer is.
    pixels: bool,
}

#[derive(Debug)]
struct Kept {
    /// What stands in the last rows, with its colours.
    lines: Vec<String>,
    /// The person's keys go to these rows, so the client's cursor is out of sight.
    keys: bool,
}

/// No sequence of a client is this long.
const LONGEST: usize = 128;

/// How many rows below its cursor belong to a client's picture. They have to stay in view, too.
/// The blank row after its last text is one of them. Claude Code's classic renderer ends there,
/// and one row of its output would be lost if the terminal gave up that row.
#[must_use]
pub fn rows_below_cursor(screen: &VtScreen) -> u16 {
    let rows = screen.grid();
    let last = rows.iter().rposition(|row| row.iter().any(|&c| c != ' '));
    let end = last.map_or(0, |last| (last + 1).min(rows.len() - 1));
    u16::try_from(end.saturating_sub(screen.cursor().0)).unwrap_or(u16::MAX)
}

/// What gives the whole terminal back when the program ends without its [`Dock`], which has
/// said what it would [leave behind](Dock::left_behind). The terminal shows its main screen.
#[must_use]
pub fn give_back((first, last): (u16, u16)) -> Vec<u8> {
    let mut out = b"\x1b7\x1b[r\x1b8".to_vec();
    Client::default().erase(first, last, &mut out);
    out
}

impl Client {
    fn region(&self, rows: u16) -> Option<(u16, u16)> {
        let (top, bottom) = (self.margins.0.max(1), self.margins.1);
        let bottom = if bottom == 0 { rows } else { bottom.min(rows) };
        (top < bottom).then_some((top, bottom))
    }

    fn holds_cursor(&mut self) -> &mut bool {
        &mut self.saved[usize::from(self.alternate)]
    }

    /// Begins to draw at any row of the terminal. `ESC 8` goes back to the client's cursor.
    fn aside(&self, out: &mut Vec<u8>) {
        out.extend(b"\x1b7");
        if self.origin {
            out.extend(b"\x1b[?6l");
        }
    }

    /// Clears the rows from `first` to `last`.
    fn erase(&self, first: u16, last: u16, out: &mut Vec<u8>) {
        if first == BELOW {
            out.extend(b"\x1b7\x1b[0m\x1b[2K\x1b[J\x1b8");
        } else if first <= last {
            self.aside(out);
            for row in first..=last {
                put(out, format_args!("\x1b[{row};1H\x1b[0m\x1b[2K"));
            }
            out.extend(b"\x1b8");
        }
    }

    /// Clears everything below a picture that has this many rows below the cursor.
    fn erase_under(&self, below: u16, out: &mut Vec<u8>) {
        self.aside(out);
        out.extend(b"\x1b[r\x1b8");
        make_room(below + 1, out);
        put(out, format_args!("\x1b7\x1b[{}B", below + 1));
        out.extend(b"\x1b[0m\x1b[2K\x1b[J\x1b8");
    }
}

/// Moves the picture up until the cursor has this many rows below it. It stays where it is if
/// there are that many already.
fn make_room(rows: u16, out: &mut Vec<u8>) {
    if rows > 0 {
        out.extend(b"\x1bD".repeat(rows.into()));
        put(out, format_args!("\x1b[{rows}A"));
    }
}

fn put(out: &mut Vec<u8>, text: std::fmt::Arguments<'_>) {
    // A vector takes everything.
    let _ = out.write_fmt(text);
}

impl Dock {
    /// Identify the image in the next set of rows. No terminal command
    /// goes out until it is safe to replace the text as well.
    pub fn icon(&mut self, id: Option<u32>) {
        self.icon = id.filter(|n| *n != 0);
    }

    pub fn shown_icon(&self) -> Option<u32> {
        self.shown_icon
    }

    pub fn remove_icon(out: &mut Vec<u8>, id: u32) {
        if id != 0 {
            put(out, format_args!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"));
        }
    }

    fn clear_icon(&mut self, out: &mut Vec<u8>) {
        if let Some(id) = self.shown_icon.take() {
            Self::remove_icon(out, id);
        }
    }

    /// How many rows the client doesn't get.
    #[must_use]
    pub fn rows(&self) -> u16 {
        let lines = self.kept.as_ref().map_or(0, |kept| kept.lines.len());
        u16::try_from(lines).unwrap_or(u16::MAX)
    }

    /// The client's last row.
    fn last(&self) -> u16 {
        self.size.0 - self.rows()
    }

    /// Whether the client is between two sequences and has nothing open that drawing would
    /// change. A terminal has one place only for a cursor to go back to.
    #[must_use]
    pub fn free(&self) -> bool {
        self.lends_cursor() && !self.client.link
    }

    /// Whether anybody else can move the cursor and bring it back.
    fn lends_cursor(&self) -> bool {
        self.between() && !self.client.saved[usize::from(self.client.alternate)]
    }

    /// Whether the client is between two sequences. It can have something open that ends when
    /// anybody else draws.
    #[must_use]
    pub fn between(&self) -> bool {
        self.at == At::Text && self.rest == 0
    }

    /// Whether the last rows wait for the client to finish something.
    #[must_use]
    pub fn waits(&self) -> bool {
        self.room_due.is_some() || self.region_due || self.lines_due
    }

    /// Whether the terminal tells the client in pixels where the pointer is, and not in cells.
    #[must_use]
    pub fn pixels(&self) -> bool {
        self.client.pixels
    }

    /// The first and the last row that the main screen would go on showing if the program
    /// ended at once, for [`give_back`].
    #[must_use]
    pub fn left_behind(&self) -> Option<(u16, u16)> {
        let last = self.size.0;
        let first = self.drawn[0].or(self.kept.is_some().then_some(last + 1));
        first.map(|first| (first, last))
    }

    /// Adds to `out` what the terminal has to get for `bytes` from the client.
    pub fn pass(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let (mut start, mut from) = (out.len(), 0);
        for (at, &byte) in bytes.iter().enumerate() {
            self.next(byte, out);
            // Not one byte is different for a client that has the whole terminal. Only where
            // it goes back to a screen with old lines, they go away.
            if self.kept.is_none() && self.waits() && self.lends_cursor() {
                out.truncate(start);
                out.extend(&bytes[from..=at]);
                self.mend(out);
                (start, from) = (out.len(), at + 1);
            }
        }
        if self.kept.is_none() {
            out.truncate(start);
            out.extend(&bytes[from..]);
        }
    }

    /// Takes the terminal's size in rows and columns, and keeps its last rows, one for each of
    /// `lines`. Without lines the client has the whole terminal. Only while it is
    /// [free](Self::free), or [between](Self::between) two sequences if it doesn't get there,
    /// and after every change of the size. The client has drawn as many rows as `below` below
    /// its cursor, and draws everything again when its own size changes.
    pub fn keep(
        &mut self,
        size: (u16, u16),
        below: u16,
        lines: &[String],
        keys: bool,
        out: &mut Vec<u8>,
    ) {
        if self.size != size {
            self.moved(size, below, out);
        }
        if self.kept.is_none() && lines.is_empty() {
            return;
        }
        let most = usize::from(size.0.saturating_sub(2));
        let lines = &lines[..lines.len().min(most)];
        self.kept = (!lines.is_empty()).then(|| Kept {
            lines: lines.to_vec(),
            keys,
        });
        // What leaves the top of the alternate screen is lost, and the client draws all of
        // that one again.
        self.room_due = Some(if self.client.alternate { 0 } else { below });
        self.lines_due = true;
        self.end_link(out);
        self.mend(out);
        self.turn_keys(out);
    }

    /// The terminal has had another size, with this many rows and columns, and has moved the kept
    /// ones, also if it has its old size again. Of several sizes since then, this is the lowest.
    pub fn moved(&mut self, size: (u16, u16), below: u16, out: &mut Vec<u8>) {
        self.clear_icon(out);
        let old = std::mem::replace(&mut self.size, size);
        // The client may not draw its picture again. So only the old lines go.
        let screen = usize::from(self.client.alternate);
        if let Some(first) = self.drawn[screen].filter(|row| *row != BELOW) {
            let lines = old.0 + 1 - first;
            self.end_link(out);
            if self.client.alternate {
                // They have moved up at most as far as the last row did, and can have been
                // drawn at their old place again since then.
                let first = first.saturating_sub(old.0.saturating_sub(size.0)).max(1);
                self.client.erase(first, old.0, out);
                self.drawn[screen] = None;
            } else if old.1 == size.1 && below.saturating_add(lines) < size.0 {
                // Whatever moves, they are still below the client's picture. Only another
                // width wraps it anew, and without room for all of it, its cursor stops at
                // the first row.
                self.client.erase_under(below, out);
                self.drawn[screen] = None;
            }
        }
        for (drawn, blank) in self.drawn.iter_mut().zip(self.blank) {
            *drawn = drawn.filter(|_| !blank).map(|_| BELOW);
        }
    }

    /// Changes what stands in the last rows, or who has the keys. Of more lines than rows, the
    /// last ones stand there, and above fewer lines there are blank rows.
    pub fn draw(&mut self, lines: &[String], keys: bool, out: &mut Vec<u8>) {
        let Some(kept) = &mut self.kept else {
            return;
        };
        kept.keys = keys;
        let rows = kept.lines.len();
        let mut drawn = vec![String::new(); rows.saturating_sub(lines.len())];
        drawn.extend_from_slice(&lines[lines.len().saturating_sub(rows)..]);
        if kept.lines != drawn {
            kept.lines = drawn;
            self.lines_due = true;
        }
        self.go_on(out);
    }

    /// Draws what waits for a client that has been silent for a while. It loses the cursor
    /// that it could have gone back to.
    pub fn insist(&mut self, out: &mut Vec<u8>) {
        if self.waits() && self.between() {
            self.end_link(out);
            self.mend(out);
        }
    }

    /// The client has ended, perhaps in the middle of a sequence. The terminal must not wait
    /// for the rest.
    pub fn end(&mut self, out: &mut Vec<u8>) {
        if self.kept.is_some() {
            match self.at {
                At::Osc | At::Words | At::WordsEscape => out.extend(b"\x1b\\"),
                At::Middle(_) | At::Long => out.push(0x18),
                At::Text | At::Escape | At::Csi => {}
            }
            self.end_link(out);
        }
        self.client.link = false;
        self.at = At::Text;
        self.rest = 0;
        self.client.saved = [false; 2];
        self.begun.clear();
    }

    fn end_link(&mut self, out: &mut Vec<u8>) {
        if std::mem::take(&mut self.client.link) {
            out.extend(b"\x1b]8;;\x1b\\");
        }
    }

    /// Takes the client's cursor out of sight while the person's keys go elsewhere, and gives
    /// it back afterwards. Pasted text must arrive as such, or a new line in it sends an answer.
    fn turn_keys(&mut self, out: &mut Vec<u8>) {
        let keys = self.kept.as_ref().is_some_and(|kept| kept.keys);
        if std::mem::replace(&mut self.turned, keys) == keys {
            return;
        }
        if keys {
            self.hold_keys(out);
        } else {
            if !self.client.hides_cursor {
                out.extend(b"\x1b[?25h");
            }
            if !self.client.brackets_pastes {
                out.extend(b"\x1b[?2004l");
            }
        }
    }

    fn undone(&mut self, region: bool) {
        if self.kept.is_some() {
            self.lines_due = true;
            self.region_due |= region;
        }
    }

    /// Puts back what the client has undone, and what the screen lacks that it went to. Only
    /// while the client lends its cursor.
    fn mend(&mut self, out: &mut Vec<u8>) {
        if self.room_due.is_some() || self.lines_due && !self.client.link {
            self.clear_icon(out);
        }
        let (all, first) = (self.size.0, self.last() + 1);
        let drawn = &mut self.drawn[usize::from(self.client.alternate)];
        if let Some(below) = self.room_due.take() {
            // Old lines must not move up with the client's picture.
            if let Some(old) = drawn.take() {
                self.client.erase(old, all, out);
            }
            self.client.aside(out);
            out.extend(b"\x1b[r\x1b8");
            if self.kept.is_some() {
                make_room(self.rows() + below.min(all), out);
            }
            self.region_due = true;
        }
        // An open link would go on in the lines.
        let lines = self.lines_due && !self.client.link;
        self.lines_due &= self.client.link;
        if !self.region_due && !lines {
            return;
        }
        self.client.aside(out);
        if std::mem::take(&mut self.region_due) {
            match self.client.region(first - 1).unwrap_or((1, first - 1)) {
                (1, last) if last == all => out.extend(b"\x1b[r"),
                (top, bottom) => put(out, format_args!("\x1b[{top};{bottom}r")),
            }
        }
        if let Some(kept) = self.kept.as_ref().filter(|_| lines) {
            // Letters are letters again, whatever character set the client has chosen.
            out.extend(b"\x0f\x1b(B");
            for (row, line) in (first..).zip(&kept.lines) {
                put(out, format_args!("\x1b[{row};1H\x1b[0m\x1b[2K{line}"));
            }
            self.shown_icon = self.icon;
            self.drawn[usize::from(self.client.alternate)] = Some(first);
            self.blank[usize::from(self.client.alternate)] = false;
            self.drew = true;
        }
        out.extend(b"\x1b8");
    }

    fn next(&mut self, byte: u8, out: &mut Vec<u8>) {
        use At::{Csi, Escape, Long, Middle, Osc, Text, Words, WordsEscape};
        let at = self.at;
        self.rest = match (at, byte) {
            (Text, 0x80..=0xbf) => self.rest.saturating_sub(1),
            (Text, 0xc0..=0xdf) => 1,
            (Text, 0xe0..=0xef) => 2,
            (Text, 0xf0..=0xf7) => 3,
            _ => 0,
        };
        self.at = match (at, byte) {
            // Both end any sequence before its time.
            (_, 0x18 | 0x1a) => {
                out.push(byte);
                Text
            }
            (Osc, 0x1b) => {
                self.string_ends();
                WordsEscape
            }
            (Words, 0x1b) => WordsEscape,
            (WordsEscape, b'\\') => {
                out.extend(b"\x1b\\");
                Text
            }
            (WordsEscape, _) if self.hands_on() => {
                out.extend([0x1b, byte]);
                self.remember(0x1b);
                self.remember(byte);
                Words
            }
            (WordsEscape, _) => {
                // Something else cut the string short, and the terminal must not wait for its end.
                out.extend(b"\x1b\\");
                self.escape(byte, out)
            }
            (_, 0x1b) => Escape,
            (Escape, _) => self.escape(byte, out),
            (Middle(_), 0x20..=0x2f) => {
                out.push(byte);
                at
            }
            (Middle(mark), _) => {
                out.push(byte);
                if (mark, byte) == (b'#', b'8') {
                    self.client.margins = (0, 0);
                    self.undone(true);
                }
                Text
            }
            (Csi, 0x40..=0x7e) => {
                self.control(byte, out);
                Text
            }
            (Csi, 0x20..=0x3f) if self.begun.len() < LONGEST => {
                self.begun.push(byte);
                Csi
            }
            (Csi, 0x20..=0x3f) => {
                out.extend(b"\x1b[");
                out.append(&mut self.begun);
                out.push(byte);
                Long
            }
            // A control in the middle of a sequence works by itself, and the sequence goes on.
            (Csi, 0x00..=0x1f) => {
                out.push(byte);
                Csi
            }
            (Csi, _) => Csi,
            (Osc, 7) => {
                out.push(byte);
                self.string_ends();
                Text
            }
            (Osc | Words, _) => {
                out.push(byte);
                self.remember(byte);
                at
            }
            (Long, 0x40..=0x7e) => {
                out.push(byte);
                self.undone(true);
                Text
            }
            (Text, b' '..=b'~' | 0x80..) => {
                out.push(byte);
                self.follow(byte);
                Text
            }
            (Text | Long, _) => {
                out.push(byte);
                at
            }
        };
        if self.kept.is_some() {
            self.go_on(out);
        }
    }

    /// Draws what waits, as far as the client leaves room for it. Between two sequences only:
    /// anything else would end the one that has begun.
    fn go_on(&mut self, out: &mut Vec<u8>) {
        if self.waits() && self.lends_cursor() {
            self.mend(out);
        }
        if self.between() {
            self.turn_keys(out);
        }
    }

    /// Keeps the first part of a string.
    fn remember(&mut self, byte: u8) {
        if self.begun.len() < LONGEST {
            self.begun.push(byte);
        }
    }

    /// Whether this is a string that tmux or GNU screen hands on to the terminal around it. An
    /// Escape belongs to it, unless a backslash follows. It ends any other string.
    fn hands_on(&self) -> bool {
        self.begun.strip_prefix(b"P").is_some_and(|words| {
            words.is_empty() || words.starts_with(b"\x1b") || words.starts_with(b"tmux;")
        })
    }

    /// Takes one more byte of the client's text.
    fn follow(&mut self, byte: u8) {
        if !matches!(byte, 0x80..=0xbf) || self.letter.len() > 3 {
            self.letter.clear();
        }
        self.letter.push(byte);
        self.drew = false;
    }

    fn escape(&mut self, byte: u8, out: &mut Vec<u8>) -> At {
        self.begun.clear();
        if byte == b'[' {
            return At::Csi;
        }
        if byte < 0x20 {
            out.push(byte);
            return At::Escape;
        }
        out.extend([0x1b, byte]);
        match byte {
            b']' => return At::Osc,
            b'P' | b'_' | b'^' | b'X' => {
                self.remember(byte);
                return At::Words;
            }
            0x20..=0x2f => return At::Middle(byte),
            b'7' => *self.client.holds_cursor() = true,
            b'8' => *self.client.holds_cursor() = false,
            b'c' => {
                self.client = Client::default();
                self.undone(true);
                self.hold_keys(out);
            }
            _ => {}
        }
        At::Text
    }

    /// Takes the end of a string. `8;options;address` begins a link, and one without an address
    /// ends it.
    fn string_ends(&mut self) {
        if let Some(link) = self.begun.strip_prefix(b"8;") {
            let options = link.iter().position(|b| *b == b';');
            self.client.link = options.is_none_or(|at| at + 1 < link.len());
        }
    }

    /// Takes the last byte of `CSI begun last`.
    fn control(&mut self, last: u8, out: &mut Vec<u8>) {
        let begun = std::mem::take(&mut self.begun);
        let end = self.kept.is_some().then(|| self.last());
        let numbers = numbers(&begun);
        match (numbers, last, end) {
            (Some([row, _]), b'd', Some(end)) if row > end => {
                return put(out, format_args!("\x1b[{end}d"));
            }
            (Some([row, col]), b'H' | b'f', Some(end)) if row > end => {
                return put(out, format_args!("\x1b[{end};{}H", col.max(1)));
            }
            // This way down has no end at a region.
            (Some([rows, _]), b'e', Some(_)) => {
                return put(out, format_args!("\x1b[{}B", rows.max(1)));
            }
            (Some([top, bottom]), b'r', _) => {
                let before = std::mem::replace(&mut self.client.margins, (top, bottom));
                if let Some(end) = end {
                    match self.client.region(end) {
                        Some((top, bottom)) => put(out, format_args!("\x1b[{top};{bottom}r")),
                        // No terminal takes a region like this.
                        None => self.client.margins = before,
                    }
                    return;
                }
            }
            (Some([times, _]), b'b', Some(_)) if self.drew => {
                if !self.letter.is_empty() {
                    out.extend(&self.letter);
                    self.drew = false;
                    if times > 1 {
                        put(out, format_args!("\x1b[{}b", times - 1));
                    }
                }
                return;
            }
            // kitty and the Linux console clear what is in view for 3, too.
            (Some([0 | 2 | 3 | 22, _]), b'J', _) => self.undone(false),
            (Some(_), b's', _) if begun.is_empty() => *self.client.holds_cursor() = true,
            (Some(_), b'u', _) if begun.is_empty() => *self.client.holds_cursor() = false,
            _ => {}
        }
        if modes(&begun, last).any(|mode| matches!(mode, b"47" | b"1047" | b"1049")) {
            self.leave(out);
        }
        out.extend(b"\x1b[");
        out.extend(&begun);
        out.push(last);
        if numbers.is_none() {
            self.marked(&begun, last, out);
        }
    }

    /// Takes the lines off the screen that the client is about to leave. Nobody can say where
    /// they stand there once the terminal gets another size.
    fn leave(&mut self, out: &mut Vec<u8>) {
        self.clear_icon(out);
        let screen = usize::from(self.client.alternate);
        if self.kept.is_some()
            && !self.client.saved[screen]
            && let Some(first) = self.drawn[screen].filter(|row| *row != BELOW)
        {
            self.client.erase(first, self.size.0, out);
            self.blank[screen] = true;
        }
    }

    /// Follows a control that has more than numbers in it.
    fn marked(&mut self, begun: &[u8], last: u8, out: &mut Vec<u8>) {
        for mode in modes(begun, last) {
            self.mode(mode, last == b'h', out);
        }
        match (begun.last(), last) {
            (Some(b'!'), b'p') => {
                let Client {
                    alternate,
                    brackets_pastes,
                    pixels,
                    ..
                } = self.client;
                self.client = Client {
                    alternate,
                    brackets_pastes,
                    pixels,
                    ..Client::default()
                };
                self.undone(true);
                self.hold_keys(out);
            }
            // These change every cell of a rectangle.
            (Some(b'$'), b'r' | b't' | b'v' | b'x' | b'z' | b'{') => self.undone(false),
            _ if last == b'J' => self.undone(false),
            _ => {}
        }
    }

    fn mode(&mut self, mode: &[u8], on: bool, out: &mut Vec<u8>) {
        match mode {
            // Another width clears the screen and sets the region back.
            b"3" => {
                self.client.margins = (0, 0);
                self.undone(true);
            }
            b"6" => self.client.origin = on,
            b"25" => {
                self.client.hides_cursor = !on;
                self.hold_keys(out);
            }
            b"47" | b"1047" | b"1049" => {
                self.client.alternate = on;
                // One mode clears the alternate screen on the way there, one on the way back.
                if (mode == b"1049" && on) || (mode == b"1047" && !on) {
                    self.drawn[1] = None;
                }
                // The terminal itself has just used the place for a cursor.
                if mode == b"1049" {
                    *self.client.holds_cursor() = false;
                }
                self.undone(true);
                let first = self.kept.is_some().then(|| self.last() + 1);
                // Rows can come, change their number, and go while this screen is out of sight.
                // What is old there has to go before the client draws in its place.
                let drawn = self.drawn[usize::from(on)];
                if drawn != first && (!on || drawn.is_some()) {
                    self.room_due = Some(0);
                }
            }
            b"1048" => *self.client.holds_cursor() = on,
            // Each of them replaces the others.
            b"1005" | b"1006" | b"1015" | b"1016" => {
                self.client.pixels = on && mode == b"1016";
            }
            b"2004" => {
                self.client.brackets_pastes = on;
                self.hold_keys(out);
            }
            _ => {}
        }
    }

    /// The client may have shown its cursor again, or turned off what marks a paste.
    fn hold_keys(&self, out: &mut Vec<u8>) {
        if self.turned {
            out.extend(b"\x1b[?25l\x1b[?2004h");
        }
    }
}

/// The private modes that a control turns on or off.
fn modes(begun: &[u8], last: u8) -> impl Iterator<Item = &[u8]> {
    let modes = begun.strip_prefix(b"?");
    let modes = modes.filter(|_| matches!(last, b'h' | b'l'));
    modes
        .into_iter()
        .flat_map(|modes| modes.split(|b| *b == b';'))
}

/// The first two numbers of a control, where 0 stands for none. Nothing if it has other marks.
fn numbers(begun: &[u8]) -> Option<[u16; 2]> {
    let mut numbers = [0u16; 2];
    let mut at = 0;
    for byte in begun {
        match byte {
            b'0'..=b'9' => {
                if let Some(number) = numbers.get_mut(at) {
                    *number = number
                        .saturating_mul(10)
                        .saturating_add(u16::from(byte - b'0'));
                }
            }
            b';' => at += 1,
            _ => return None,
        }
    }
    Some(numbers)
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Whatever numbers a client sends, what scrolls is above the last rows.
    // [terminal.safe]
    #[kani::proof]
    #[kani::unwind(8)]
    fn proof_a_region_ends_above_the_last_rows() {
        let bytes: [u8; 7] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= bytes.len());
        let begun = &bytes[..len];
        let last: u16 = kani::any();
        let Some([first, end]) = numbers(begun) else {
            kani::cover!(len == 7, "a control with other marks");
            return;
        };
        let client = Client {
            margins: (first, end),
            ..Client::default()
        };
        let Some((top, bottom)) = client.region(last) else {
            kani::cover!(first > end && end > 0, "a region that no terminal takes");
            return;
        };
        assert!(1 <= top && top < bottom);
        assert!(bottom <= last);
        assert!(bottom == last || bottom == end);
        kani::cover!(top == 2 && bottom == 5, "a region of the client's own");
        kani::cover!(end > last, "a region cut at the last rows");
        kani::cover!(first == 0 && end == u16::MAX, "a number too large to count");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const COLS: usize = 12;
    const ALL: u16 = 10;
    const LEFT: u16 = 7;
    const SIZE: (u16, u16) = (ALL, 12);

    fn lines() -> Vec<String> {
        ["one", "two", "three"].map(String::from).to_vec()
    }

    /// Opened on an empty screen with the cursor in its first row.
    fn docked(keys: bool) -> (Dock, Vec<u8>) {
        let (mut dock, mut out) = (Dock::default(), Vec::new());
        dock.keep(SIZE, 0, &lines(), keys, &mut out);
        assert_eq!(dock.rows(), ALL - LEFT);
        (dock, out)
    }

    fn passed(dock: &mut Dock, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        dock.pass(bytes, &mut out);
        out
    }

    #[test]
    fn only_what_reaches_past_the_clients_rows_changes() {
        const ROWS: &str = "\x0f\x1b(B\x1b[8;1H\x1b[0m\x1b[2Kone\x1b[9;1H\x1b[0m\x1b[2Ktwo\x1b[10;1H\x1b[0m\x1b[2Kthree";
        let rows = format!("\x1b7{ROWS}\x1b8");
        let both = format!("\x1b7\x1b[1;7r{ROWS}\x1b8");
        // Before the client goes to the other screen, and before it comes back.
        let gone =
            "\x1b7\x1b[8;1H\x1b[0m\x1b[2K\x1b[9;1H\x1b[0m\x1b[2K\x1b[10;1H\x1b[0m\x1b[2K\x1b8";
        for (given, expected) in [
            // What stays within the region, or draws nothing.
            ("─ text\r\n\t\x08\x07", None),
            (
                "\x1b[7;3H\x1b[7d\x1b[99C\x1b[9B\x1b[2K\x1b[3L\x1b[2M\x1b[2S\x1b[T\x1bM\x1bD",
                None,
            ),
            (
                "\x1b[1J\x1b[31;1m\x1b[?2026h\x1b[?1000h\x1b[>1u\x1b[<u\x1b[2 q\x1b[6n",
                None,
            ),
            (
                "\x1b]0;a [2J title\x07\x1bP+q544e\x1b\\\x1b_Ga=T;AA\x1b\\",
                None,
            ),
            // What tmux and GNU screen hand on to the terminal around them.
            (
                "\x1bPtmux;\x1b\x1b]777;notify;a;b\x07\x1b\\\x1bPtmux;\x1b\x1b]11;?\x1b\x1b\\\x1b\\",
                None,
            ),
            ("\x1bP\x1b]52;c;QQ==\x07\x1b\\x", None),
            // Anything else ends where the next sequence begins.
            ("\x1bP+q5\x1b[1mx", Some("\x1bP+q5\x1b\\\x1b[1mx".into())),
            (
                "\x1b_Ptmux;\x1b[1mx",
                Some("\x1b_Ptmux;\x1b\\\x1b[1mx".into()),
            ),
            // A row past the end is the client's last one.
            (
                "\x1b[8;3H\x1b[10;f\x1b[999d",
                Some("\x1b[7;3H\x1b[7;1H\x1b[7d".into()),
            ),
            // This one would go on below the region.
            ("\x1b[9e\x1b[e", Some("\x1b[9B\x1b[1B".into())),
            // So is the end of its region.
            ("\x1b[r", Some("\x1b[1;7r".into())),
            (
                "\x1b[2;5r\x1b[3r\x1b[2;10r",
                Some("\x1b[2;5r\x1b[3;7r\x1b[2;7r".into()),
            ),
            // Its own terminal wouldn't take this one.
            ("\x1b[8;9r", Some(String::new())),
            // What clears the last rows is followed by them.
            ("\x1b[J", Some(format!("\x1b[J{rows}"))),
            ("\x1b[2Jx", Some(format!("\x1b[2J{rows}x"))),
            ("\x1b[22J", Some(format!("\x1b[22J{rows}"))),
            ("\x1b[3J", Some(format!("\x1b[3J{rows}"))),
            ("\x1b[?1049h", Some(format!("{gone}\x1b[?1049h{both}"))),
            (
                "\x1b[?25;1049l",
                Some(format!("{gone}\x1b[?25;1049l{both}")),
            ),
            ("\x1bc", Some(format!("\x1bc{both}"))),
            ("\x1b[!p", Some(format!("\x1b[!p{both}"))),
            ("\x1b#8", Some(format!("\x1b#8{both}"))),
            // The client's cursor to go back to is its own.
            (
                "\x1b7\x1b[J\x1b[Hx\x1b8y",
                Some(format!("\x1b7\x1b[J\x1b[Hx\x1b8{rows}y")),
            ),
            (
                "\x1b[s\x1b[2J\x1b[u",
                Some(format!("\x1b[s\x1b[2J\x1b[u{rows}")),
            ),
            // A link doesn't reach into the last rows.
            (
                "\x1b]8;;https://a.b\x1b\\\x1b[Jx\x1b]8;;\x1b\\",
                Some(format!(
                    "\x1b]8;;https://a.b\x1b\\\x1b[Jx\x1b]8;;\x1b\\{rows}"
                )),
            ),
        ] {
            let expected = expected.unwrap_or_else(|| given.to_owned());
            let whole = passed(&mut docked(false).0, given.as_bytes());
            assert_eq!(String::from_utf8_lossy(&whole), expected, "{given:?}");
            let mut dock = docked(false).0;
            let split: Vec<u8> = given
                .bytes()
                .flat_map(|b| passed(&mut dock, &[b]))
                .collect();
            assert_eq!(split, whole, "{given:?} byte by byte");
        }
    }

    #[test]
    fn the_clients_cursor_comes_back_as_it_left_it() {
        for (shown, back) in [
            ("", "\x1b[?25h\x1b[?2004l"),
            ("\x1b[?25l\x1b[?2004h", ""),
            ("\x1b[?25l\x1b[?25h\x1b[?2004h", "\x1b[?25h"),
            ("\x1b[?2004h\x1b[?25h", "\x1b[?25h"),
        ] {
            let (mut dock, opened) = docked(true);
            assert!(opened.ends_with(b"\x1b8\x1b[?25l\x1b[?2004h"));
            // The client can't bring it into sight in the meantime.
            let meanwhile = passed(&mut dock, shown.as_bytes());
            if !shown.is_empty() {
                assert!(meanwhile.ends_with(b"\x1b[?25l\x1b[?2004h"), "{shown:?}");
            }
            let mut out = Vec::new();
            dock.draw(&lines(), false, &mut out);
            assert_eq!(String::from_utf8_lossy(&out), back, "{shown:?}");
        }
    }

    #[test]
    fn fewer_or_more_lines_than_rows_end_where_the_terminal_ends() {
        for (lines, last) in [
            (&["ONE"][..], ["", "", "ONE"]),
            (&["ONE", "TWO", "THREE", "FOUR"], ["TWO", "THREE", "FOUR"]),
            (&[], [""; 3]),
        ] {
            let (mut dock, mut out) = docked(false);
            dock.pass(b"client", &mut out);
            let lines: Vec<_> = lines.iter().map(|line| (*line).to_owned()).collect();
            dock.draw(&lines, false, &mut out);
            let mut screen = VtScreen::new(usize::from(ALL), COLS, 0);
            screen.feed(&out);
            let rows = screen.visible_lines();
            assert_eq!(rows[usize::from(LEFT)..], last, "{lines:?}");
            assert_eq!(rows[0], "client");
        }
    }

    #[test]
    fn new_text_waits_for_the_end_of_a_sequence() {
        const KEYS: &str = "\x1b[?25l\x1b[?2004h";
        for (begun, rest, at_once) in [
            ("\x1b]0;a", " title\x07", ""),
            ("\x1bPtmux;\x1b\x1b]777;notify;a", ";b\x07\x1b\\", ""),
            // Who has the keys changes nothing that a client has open here.
            ("\x1b7\x1b[3;3H", "x\x1b8", KEYS),
            ("\x1b]8;;https://a.b\x07x", "\x1b]8;;\x07", KEYS),
        ] {
            let mut dock = docked(false).0;
            assert_eq!(passed(&mut dock, begun.as_bytes()), begun.as_bytes());
            let mut out = Vec::new();
            dock.draw(&["ONE".into()], true, &mut out);
            assert_eq!(String::from_utf8(out).unwrap(), at_once, "{begun:?}");
            assert!(dock.waits() && !dock.free(), "{begun:?}");
            let after = String::from_utf8(passed(&mut dock, rest.as_bytes())).unwrap();
            assert!(
                after.starts_with(rest) && after.contains("ONE"),
                "{begun:?}"
            );
            assert_eq!(after.ends_with(KEYS), at_once.is_empty(), "{begun:?}");
            assert!(!dock.waits() && dock.free(), "{begun:?}");
        }
        // A client that never goes back to its cursor doesn't hold the rows forever.
        let (mut dock, mut out) = (docked(false).0, Vec::new());
        passed(&mut dock, b"\x1b7");
        dock.draw(&["ONE".into()], false, &mut out);
        assert!(out.is_empty());
        dock.insist(&mut out);
        assert!(String::from_utf8(out).unwrap().contains("ONE"));
        // Half a character can't be drawn over.
        let (mut dock, mut out) = (docked(false).0, Vec::new());
        passed(&mut dock, "─".as_bytes().split_at(1).0);
        dock.draw(&["ONE".into()], true, &mut out);
        dock.insist(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn a_client_that_ended_leaves_the_terminal_usable() {
        for begun in [
            "",
            "\x1b[3",
            "\x1b",
            "\x1b]0;half",
            "\x1b(",
            "\x1b7",
            "\x1b]8;;a\x07",
        ] {
            let (mut dock, mut out) = docked(false);
            dock.pass(begun.as_bytes(), &mut out);
            dock.end(&mut out);
            assert!(dock.free(), "{begun:?}");
            dock.keep(SIZE, 0, &[], false, &mut out);
            let mut screen = VtScreen::new(usize::from(ALL), COLS, 0);
            screen.feed(&out);
            assert_eq!(
                screen.visible_lines(),
                vec![""; usize::from(ALL)],
                "{begun:?}"
            );
            // The region is gone, so a shell has every row again.
            screen.feed(b"\x1b[10;1Hend\n");
            assert_eq!(screen.visible_lines()[8], "end", "{begun:?}");
        }
    }

    // [sessions.live] [terminal.safe] The client can have its own pictures.
    // Clear only the wrapper's, also when leaving the alternate screen.
    #[test]
    fn the_dock_removes_its_own_icon_with_its_rows() {
        let mut dock = Dock::default();
        let mut out = Vec::new();
        let lines = vec!["icon".to_owned()];
        let clear = "\x1b_Ga=d,d=I,i=1234,q=2\x1b\\";
        dock.icon(Some(1234));
        dock.keep((24, 80), 0, &lines, false, &mut out);
        assert_eq!(dock.shown_icon(), Some(1234));
        out.clear();
        dock.draw(&lines, false, &mut out);
        assert!(out.is_empty());
        for control in ["\x1b[?1049h", "\x1b[?1049l"] {
            out.clear();
            dock.pass(control.as_bytes(), &mut out);
            let text = std::str::from_utf8(&out).unwrap();
            assert!(text.contains(clear) && text.contains(control));
            assert!(!text.contains("d=A"));
        }
        out.clear();
        dock.moved((24, 60), 0, &mut out);
        assert!(out.starts_with(clear.as_bytes()));
        dock.keep((24, 60), 0, &lines, false, &mut out);
        out.clear();
        dock.icon(None);
        dock.draw(&["text".into()], false, &mut out);
        assert!(out.starts_with(clear.as_bytes()));
        assert_eq!(dock.shown_icon(), None);
        out.clear();
        dock.keep((24, 60), 0, &[], false, &mut out);
        assert!(!out.windows(3).any(|w| w == b"\x1b_G"));
    }

    /// The terminal of a client that has drawn seven rows, with its cursor in the last one.
    struct Seen {
        dock: Dock,
        screen: VtScreen,
    }

    impl Seen {
        fn new() -> Self {
            let mut seen = Self {
                dock: Dock::default(),
                screen: VtScreen::new(usize::from(ALL), COLS, 99),
            };
            seen.client("1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7");
            seen
        }

        fn client(&mut self, output: &str) {
            let out = passed(&mut self.dock, output.as_bytes());
            self.screen.feed(&out);
        }

        fn keep(&mut self, size: (u16, u16), lines: &[&str]) {
            self.keep_below(size, 0, lines);
        }

        fn keep_below(&mut self, size: (u16, u16), below: u16, lines: &[&str]) {
            let (rows, cols) = (usize::from(size.0), usize::from(size.1));
            self.screen.resize(rows, cols);
            let lines: Vec<String> = lines.iter().copied().map(String::from).collect();
            let mut out = Vec::new();
            self.dock.keep(size, below, &lines, false, &mut out);
            self.screen.feed(&out);
        }

        fn shows(&self, expected: &str) {
            assert_eq!(self.screen.visible_lines().concat(), expected);
        }
    }

    #[test]
    fn a_screen_out_of_sight_catches_up_when_the_client_goes_back_to_it() {
        // The rows went away.
        let mut seen = Seen::new();
        seen.keep(SIZE, &["a", "b", "c"]);
        seen.client("\x1b[?1049h\x1b[Hx");
        seen.shows("xabc");
        seen.keep(SIZE, &[]);
        seen.shows("x");
        seen.client("\x1b[?1049l+");
        seen.shows("1234567+");
        assert!(!seen.dock.waits() && seen.dock.left_behind().is_none());
        // Fewer are left, and nothing moves for them.
        let mut seen = Seen::new();
        seen.keep(SIZE, &["a", "b", "c"]);
        seen.client("\x1b[?1049h");
        seen.keep(SIZE, &["d"]);
        seen.client("\x1b[?1049l+");
        seen.shows("1234567+d");
        assert_eq!(seen.screen.scrollback_len(), 0);
        // More came, and the client's cursor stands where they go.
        let mut seen = Seen::new();
        seen.keep(SIZE, &["a", "b", "c"]);
        seen.client("\x1b[?1049h");
        seen.keep(SIZE, &["d", "e", "f", "g", "h"]);
        seen.client("\x1b[?1049l+");
        seen.shows("34567+defgh");
        // What the client drew went up, and nothing that stood below it.
        let all = seen.screen.tail_text(99);
        assert!(
            all.ends_with("1\n2\n3\n4\n5\n6\n7+\nd\ne\nf\ng\nh"),
            "{all}"
        );
        assert!(!all.contains(['a', 'b', 'c']), "{all}");
        // The first ones came.
        let mut seen = Seen::new();
        seen.client("\r\n8\r\n9\r\n0\x1b[?1049h");
        seen.keep(SIZE, &["a", "b"]);
        seen.client("\x1b[?1049l+");
        seen.shows("34567890+ab");
    }

    #[test]
    fn no_line_stays_behind_when_the_terminal_gets_another_size() {
        for size in [(14, 12), (8, 12), (10, 30), (10, 5)] {
            let mut seen = Seen::new();
            seen.keep(SIZE, &["a", "b", "c"]);
            seen.keep(size, &["d", "e"]);
            assert!(
                !seen
                    .screen
                    .visible_lines()
                    .concat()
                    .contains(['a', 'b', 'c'])
            );
            assert!(seen.screen.visible_lines().concat().ends_with("de"));
            // The same for a screen out of sight, after the rows have gone.
            let mut seen = Seen::new();
            seen.keep(SIZE, &["a", "b", "c"]);
            seen.client("\x1b[?1049h");
            seen.keep(SIZE, &[]);
            seen.keep(size, &[]);
            seen.client("\x1b[?1049l");
            assert!(
                !seen
                    .screen
                    .visible_lines()
                    .concat()
                    .contains(['a', 'b', 'c'])
            );
        }
    }

    /// The lines can be drawn again before anybody follows the terminal's size.
    #[test]
    fn no_line_stays_behind_when_the_terminal_had_another_size_for_a_while() {
        for start in ["", "\x1b[?1049h\x1b[H"] {
            for rows in [6u16, 7, 9, 12] {
                let mut seen = Seen::new();
                seen.client(start);
                seen.keep(SIZE, &["a", "b", "c"]);
                for (rows, lines) in [(rows, ["d", "e", "f"]), (ALL, ["g", "h", "i"])] {
                    seen.screen.resize(rows.into(), COLS);
                    let mut out = Vec::new();
                    seen.dock.draw(&lines.map(String::from), false, &mut out);
                    seen.screen.feed(&out);
                }
                let mut out = Vec::new();
                seen.dock.keep((rows, 12), 0, &[], false, &mut out);
                seen.dock.keep(SIZE, 0, &["j".into()], false, &mut out);
                seen.screen.feed(&out);
                let shown = seen.screen.visible_lines().concat();
                let old = shown.trim_start_matches(|digit: char| digit.is_ascii_digit());
                assert_eq!(old, "j", "{start:?} {rows}");
            }
        }
    }

    /// Some clients draw nothing again when only the height changes.
    #[test]
    fn a_terminal_of_another_height_keeps_the_clients_picture() {
        const PICTURE: [&str; 5] = ["text", "────", "> typed", "────", "footer"];
        for (height, alternate) in (6..16).flat_map(|rows| [(rows, false), (rows, true)]) {
            let mut seen = Seen {
                dock: Dock::default(),
                screen: VtScreen::new(usize::from(ALL), COLS, 99),
            };
            if alternate {
                seen.client("\x1b[?1049h\x1b[H");
            }
            seen.client(&format!("{}\x1b[2A\x1b[8G", PICTURE.join("\r\n")));
            seen.keep_below(SIZE, 2, &["a", "b"]);
            seen.keep_below((height, 12), 2, &["c"]);
            let all = seen.screen.tail_text(99);
            // The client draws the alternate screen again after a change of its size.
            if !alternate || height >= ALL {
                let drawn: Vec<&str> = all.lines().filter(|row| !row.is_empty()).collect();
                assert_eq!(drawn[..5], PICTURE, "{height} rows, {alternate}");
                assert_eq!(drawn[5..], ["c"], "{height} rows, {alternate}");
            }
            // A terminal that loses many rows can lose the one with the cursor, too.
            if height + 2 >= ALL && (!alternate || height >= ALL) {
                let (row, col) = seen.screen.cursor();
                assert_eq!(seen.screen.visible_lines()[row], "> typed");
                assert_eq!(col, 7);
            }
            assert!(!all.contains(['a', 'b']), "{all} in {height} rows");
            assert!(all.trim_end().ends_with('c'), "{all} in {height} rows");
        }
    }

    /// It joins the rows again that it wrapped, so old lines come closer to the cursor. The
    /// client draws everything again after that.
    #[test]
    fn no_line_stays_behind_when_the_terminal_gets_wider() {
        let mut seen = Seen::new();
        seen.client("> typed\r\na long footer\x1b[2A");
        seen.keep_below(SIZE, 2, &["X", "Y"]);
        seen.screen = VtScreen::new(usize::from(ALL), 30, 0);
        seen.screen
            .feed(b"> typed\r\na long footer\r\nX\r\nY\x1b[3A");
        seen.keep_below((ALL, 30), 2, &["c"]);
        let all = seen.screen.visible_lines().join("\n");
        assert!(all.ends_with("\nc"), "{all}");
        assert!(!all.contains(['X', 'Y']), "{all}");
    }

    /// The client is on the other screen while the terminal gets another height.
    #[test]
    fn a_visit_to_the_other_screen_costs_the_client_nothing() {
        let mut seen = Seen::new();
        seen.client("\x1b[3A");
        seen.keep_below(SIZE, 3, &["a", "b", "c"]);
        seen.shows("1234567abc");
        seen.client("\x1b[?1049h\x1b[Hx");
        seen.keep((14, 12), &["d"]);
        seen.shows("xd");
        seen.client("\x1b[?1049l+");
        seen.shows("1234+567d");
        // The other way round, for a client that comes back to what it drew there.
        let mut seen = Seen::new();
        seen.client("\x1b[?47h\x1b[2;1Hx");
        seen.keep(SIZE, &["a", "b", "c"]);
        seen.client("\x1b[?47l");
        seen.keep((14, 12), &["d"]);
        seen.client("\x1b[?47h");
        seen.shows("xd");
    }

    #[test]
    fn a_letter_that_comes_again_is_the_clients_own() {
        for (given, drawn, expected) in [
            ("\x1b[5b", true, "─\x1b[4b"),
            ("\x1b[1b", true, "─"),
            ("\x1b[b", true, "─"),
            // The terminal knows it.
            ("\x1b[5b", false, "\x1b[5b"),
            ("a\x1b[5b", true, "a\x1b[5b"),
        ] {
            let mut dock = docked(false).0;
            passed(&mut dock, "x─".as_bytes());
            if drawn {
                dock.draw(&["ONE".into()], false, &mut Vec::new());
            }
            let got = passed(&mut dock, given.as_bytes());
            assert_eq!(String::from_utf8(got).unwrap(), expected, "{given:?}");
            // Once is enough.
            assert_eq!(passed(&mut dock, b"\x1b[2b"), b"\x1b[2b", "{given:?}");
        }
        // Without one, nothing comes again.
        assert_eq!(passed(&mut docked(false).0, b"\x1b[5b"), b"");
    }

    #[test]
    fn the_last_mode_says_how_the_pointer_is_reported() {
        for (output, pixels) in [
            ("\x1b[?1003;1006h", false),
            ("\x1b[?1006h\x1b[?1016h", true),
            ("\x1b[?1006;1016h\x1b[!p", true),
            ("\x1b[?1016h\x1b[?1006h", false),
            ("\x1b[?1016h\x1b[?1016l", false),
            ("\x1b[?1016h\x1bc", false),
            ("\x1b[?1016$p", false),
        ] {
            let mut dock = Dock::default();
            passed(&mut dock, output.as_bytes());
            assert_eq!(dock.pixels(), pixels, "{output:?}");
        }
    }

    /// Claude Code's classic renderer ends each row with a line feed and goes back up to its
    /// prompt. On a smaller terminal it draws its last rows again, from the top, and expects
    /// the others in the scrollback. It counts the blank row after its text, too.
    #[test]
    fn a_client_that_draws_its_last_rows_again_misses_none_of_the_others() {
        let ended = |rows: &[String]| rows.join("\r\n") + "\r\n\x1b[2C\x1b[3A";
        for (drawn, below) in (1..25).flat_map(|drawn| (1..6).map(move |below| (drawn, below))) {
            let text: Vec<String> = (1..=drawn).map(|row| format!("row {row}")).collect();
            let mut client = VtScreen::new(usize::from(ALL), COLS, 99);
            let mut terminal = client.clone();
            let (mut dock, mut out) = (Dock::default(), Vec::new());
            client.feed(ended(&text).as_bytes());
            dock.pass(ended(&text).as_bytes(), &mut out);
            let lines = vec!["below".to_owned(); below];
            dock.keep(SIZE, rows_below_cursor(&client), &lines, false, &mut out);

            let left = usize::from(ALL - dock.rows());
            let erased = "\x1b[2K\x1b[1B".repeat(left);
            let again = ended(&text[text.len().saturating_sub(left - 1)..]);
            dock.pass(format!("\x1b[H{erased}\x1b[H{again}").as_bytes(), &mut out);
            terminal.feed(&out);
            let all = terminal.tail_text(99);
            let rows: Vec<&str> = all.lines().filter(|row| row.starts_with("row")).collect();
            assert_eq!(rows, text, "{below} rows below");
        }
    }

    #[test]
    fn a_program_that_ends_at_once_can_give_the_terminal_back() {
        for (output, lines) in [
            ("", &["a", "b", "c"][..]),
            // They stand on the alternate screen only, or on the main one only.
            ("\x1b[?1049h", &["a", "b", "c"]),
            ("\x1b7\x1b[?47h", &[]),
        ] {
            let mut seen = Seen::new();
            if lines.is_empty() {
                seen.keep(SIZE, &["a", "b", "c"]);
            }
            seen.client(output);
            seen.keep(SIZE, lines);
            seen.screen.feed(b"\x1b[?1049l");
            seen.screen
                .feed(&give_back(seen.dock.left_behind().unwrap()));
            seen.shows("1234567");
            seen.screen.feed(b"\x1b[10;1Hend\n");
            seen.shows("234567end");
        }
        assert!(Seen::new().dock.left_behind().is_none());
    }

    /// What a client draws.
    fn drawing() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            4 => "[a-z ─❯日]{1,16}".prop_map(String::into_bytes),
            2 => prop::sample::select(vec!["\r", "\n", "\r\n", "\t", "\x08", "\x07"])
                .prop_map(|c| c.as_bytes().to_vec()),
            6 => (
                prop::collection::vec(0u16..14, 0..3),
                prop::sample::select(b"ABCDEFGHJKLMPSTXZ@`abdefm".to_vec()),
            )
                .prop_map(|(numbers, last)| {
                    let numbers: Vec<String> = numbers.iter().map(u16::to_string).collect();
                    format!("\x1b[{}{}", numbers.join(";"), char::from(last)).into_bytes()
                }),
            3 => prop::sample::select(vec![
                "\x1b[r", "\x1b[1;99r", "\x1b[J", "\x1b[2J", "\x1bM", "\x1bD", "\x1bE", "\x1b(B",
                "\x1b]0;title\x07", "\x1b[?25l", "\x1b[?25h", "\x1b[?2026h", "\x1b[?2026l",
                "\x1b]8;;a\x07", "\x1b]8;;\x07", "\x1b[4h", "\x1b[4l",
            ])
            .prop_map(|control| control.as_bytes().to_vec()),
        ]
    }

    /// What a client sends. It undoes itself what it has begun, the way it began it.
    fn token() -> impl Strategy<Value = Vec<u8>> {
        let around = |pairs: Vec<(&'static str, &'static str)>, part: BoxedStrategy<Vec<u8>>| {
            let parts = proptest::collection::vec(part, 0..8);
            (prop::sample::select(pairs), parts).prop_map(|((begin, end), parts)| {
                [begin.as_bytes(), &parts.concat(), end.as_bytes()].concat()
            })
        };
        let aside = around(
            vec![
                ("\x1b7", "\x1b8"),
                ("\x1b[s", "\x1b[u"),
                ("\x1b[?1048h", "\x1b[?1048l"),
            ],
            drawing().boxed(),
        );
        let drawn = prop_oneof![8 => drawing(), 1 => aside].boxed();
        let screen = around(
            vec![
                ("\x1b[?1049h", "\x1b[?1049l"),
                ("\x1b[?1047h", "\x1b[?1047l"),
                ("\x1b[?47h", "\x1b[?47l"),
            ],
            drawn.clone(),
        );
        let reset = prop::sample::select(vec!["\x1bc", "\x1b[!p"]);
        prop_oneof![
            16 => drawn,
            2 => screen,
            1 => reset.prop_map(|control| control.as_bytes().to_vec()),
        ]
    }

    #[derive(Debug, Clone)]
    enum Step {
        Client(Vec<u8>),
        Keep(usize),
        Resize((u16, u16)),
    }

    fn any_output() -> impl Strategy<Value = Vec<u8>> {
        let bytes = proptest::collection::vec(any::<u8>(), 1..8);
        proptest::collection::vec(prop_oneof![3 => token(), 1 => bytes], 0..30)
            .prop_map(|parts| parts.concat())
    }

    /// The client's rows, and its cursor.
    fn picture(screen: &VtScreen, rows: usize) -> (Vec<String>, (usize, usize)) {
        let mut lines = screen.visible_lines();
        lines.truncate(rows);
        (lines, screen.cursor())
    }

    proptest! {
        /// The person sees what the client would have drawn on a terminal of its size, with
        /// the last rows below it, however the output is split and whenever those rows change.
        #[test]
        fn the_client_draws_as_on_a_smaller_terminal(
            tokens in proptest::collection::vec(token(), 0..40),
            size in 1usize..9,
            every in 1usize..20,
        ) {
            let (mut dock, opened) = docked(false);
            let mut alone = VtScreen::new(usize::from(LEFT), COLS, 99);
            let mut both = VtScreen::new(usize::from(ALL), COLS, 99);
            both.feed(&opened);
            let mut last = lines();
            for (number, chunk) in tokens.concat().chunks(size).enumerate() {
                alone.feed(chunk);
                let mut out = passed(&mut dock, chunk);
                if number % every == 0 {
                    last.rotate_left(1);
                    dock.draw(&last, number % 2 == 0, &mut out);
                }
                both.feed(&out);
                // A sequence that has begun is still on its way.
                if !dock.between() {
                    continue;
                }
                let rows = usize::from(LEFT);
                prop_assert_eq!(picture(&both, rows), picture(&alone, rows), "{:?}", tokens);
                if !dock.waits() {
                    prop_assert_eq!(&both.visible_lines()[rows..], &last[..], "{:?}", tokens);
                }
            }
        }

        /// A client that has the whole terminal is alone with it.
        #[test]
        fn nothing_changes_while_no_row_is_kept(output in any_output(), at in 0usize..200) {
            let mut dock = Dock::default();
            let (first, second) = output.split_at(at.min(output.len()));
            let passed = [passed(&mut dock, first), passed(&mut dock, second)].concat();
            prop_assert_eq!(passed, output);
        }

        /// Whatever a client sends, the last rows come and go without harm, and it gets its
        /// terminal back.
        #[test]
        fn any_output_leaves_a_whole_terminal(output in any_output(), at in 0usize..200) {
            let (first, second) = output.split_at(at.min(output.len()));
            let mut dock = Dock::default();
            let mut out = passed(&mut dock, first);
            dock.end(&mut out);
            dock.keep(SIZE, 2, &lines(), true, &mut out);
            dock.pass(second, &mut out);
            dock.draw(&["other".into()], false, &mut out);
            dock.insist(&mut out);
            dock.end(&mut out);
            dock.keep(SIZE, 0, &[], false, &mut out);
            prop_assert_eq!(dock.rows(), 0);
            // A visit to both screens clears what is left there.
            passed(&mut dock, b"\x1b[?47h\x1b[?47l");
            prop_assert_eq!(passed(&mut dock, &output), output);
        }

        /// Whatever happens in whatever order, the last rows are the ones that were given
        /// last, and no older line of them stays anywhere.
        #[test]
        fn no_old_line_stays(
            steps in proptest::collection::vec(
                prop_oneof![
                    4 => token().prop_map(Step::Client),
                    1 => prop::sample::select(vec!["\x1b[?1049h", "\x1b[?1049l"])
                        .prop_map(|switch| Step::Client(switch.into())),
                    2 => (0usize..7).prop_map(Step::Keep),
                    1 => (3u16..16, 4u16..20).prop_map(Step::Resize),
                ],
                0..30,
            ),
        ) {
            let (mut dock, mut size, mut lines) = (Dock::default(), SIZE, Vec::new());
            let mut client = VtScreen::new(usize::from(ALL), COLS, 99);
            let mut terminal = client.clone();
            for (number, step) in steps.iter().enumerate() {
                let mut out = Vec::new();
                let goes = |output: &[u8]| output.windows(3).any(|s| matches!(s, b"47h" | b"49h"));
                match step {
                    // No client goes to the alternate screen while it is there.
                    Step::Client(output) if client.alternate() && goes(output) => continue,
                    Step::Client(output) => {
                        client.feed(output);
                        dock.pass(output, &mut out);
                    }
                    _ if !dock.free() => continue,
                    Step::Keep(rows) => {
                        lines = (0..*rows).map(|row| format!("#{number}.{row}")).collect();
                    }
                    Step::Resize(new) => {
                        size = *new;
                        terminal.resize(size.0.into(), size.1.into());
                    }
                }
                if !matches!(step, Step::Client(_)) {
                    lines.iter_mut().for_each(|line| line.truncate(size.1.into()));
                    dock.keep(size, rows_below_cursor(&client), &lines, false, &mut out);
                    client.resize((size.0 - dock.rows()).into(), size.1.into());
                }
                terminal.feed(&out);
                if dock.free() {
                    prop_assert!(!dock.waits());
                    let shown = terminal.visible_lines();
                    let (above, last) = shown.split_at(shown.len() - usize::from(dock.rows()));
                    prop_assert_eq!(last, &lines[..last.len()], "{:?}", steps);
                    prop_assert!(!above.concat().contains('#'), "{:?} in {:?}", above, steps);
                }
            }
            let mut out = Vec::new();
            dock.end(&mut out);
            out.extend(b"\x1b[?1049l");
            out.extend(dock.left_behind().map(give_back).unwrap_or_default());
            terminal.feed(&out);
            prop_assert!(!terminal.visible_lines().concat().contains('#'), "{:?}", steps);
        }

        /// The rows come and go around what the client has drawn: nothing of it is lost, and
        /// its cursor stays at the same letter.
        #[test]
        fn the_picture_moves_as_the_clients_terminal_shrinks(
            rows in 1usize..usize::from(ALL),
            at in (1usize..=usize::from(ALL), 1usize..=COLS),
            alternate: bool,
        ) {
            let mut output = String::new();
            if alternate {
                output.push_str("\x1b[?1049h");
            }
            for row in 1..=rows {
                output.push_str(&format!("\x1b[{row};1Hrow {row}"));
            }
            output.push_str(&format!("\x1b[{};{}H", at.0, at.1));
            let mut client = VtScreen::new(usize::from(ALL), COLS, 99);
            let mut terminal = client.clone();
            client.feed(output.as_bytes());
            let mut dock = Dock::default();
            terminal.feed(&passed(&mut dock, output.as_bytes()));

            let mut out = Vec::new();
            dock.keep(SIZE, rows_below_cursor(&client), &lines(), false, &mut out);
            terminal.feed(&out);
            let left = usize::from(LEFT);
            prop_assert_eq!(&terminal.visible_lines()[left..], &lines()[..]);
            if alternate {
                // The client draws all of this one again.
                prop_assert_eq!(terminal.cursor(), (at.0.min(left) - 1, at.1 - 1));
            } else {
                // The cursor and the blank row after the text stay in view.
                let gone = terminal.scrollback_len();
                prop_assert_eq!(gone, at.0.max(rows + 1).saturating_sub(left));
                let row = (at.0 - 1).saturating_sub(gone);
                prop_assert_eq!(terminal.cursor(), (row, at.1 - 1));
                let drawn: Vec<String> = (1..=rows).map(|row| format!("row {row}")).collect();
                let all = terminal.tail_text(99);
                prop_assert_eq!(all.lines().take(rows).collect::<Vec<_>>(), drawn);
            }

            let mut out = Vec::new();
            dock.keep(SIZE, 0, &[], false, &mut out);
            let before = picture(&terminal, left);
            terminal.feed(&out);
            prop_assert_eq!(picture(&terminal, left), before);
            prop_assert_eq!(&terminal.visible_lines()[left..], &["", "", ""]);
        }
    }

    /// Every screen of a client that was recorded, on a terminal with three more rows.
    #[test]
    fn recorded_clients_draw_as_on_their_own_terminal() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let folders = [
            folder.to_owned(),
            format!("{folder}/limits"),
            format!("{folder}/look"),
        ];
        let mut seen = 0;
        for file in folders
            .iter()
            .flat_map(|folder| std::fs::read_dir(folder).unwrap())
        {
            let path = file.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            // The names end with the columns and the rows.
            let size = name.strip_suffix(".raw").and_then(|name| {
                let (cols, rows) = name.rsplit('-').next()?.split_once('x')?;
                Some((cols.parse::<usize>().ok()?, rows.parse::<u16>().ok()?))
            });
            let Some((cols, rows)) = size else {
                continue;
            };
            let output = std::fs::read(&path).unwrap();
            let (mut dock, mut opened) = (Dock::default(), Vec::new());
            let size = (rows + 3, u16::try_from(cols).unwrap());
            dock.keep(size, 0, &lines(), false, &mut opened);
            let mut alone = VtScreen::new(usize::from(rows), cols, 500);
            let mut both = VtScreen::new(usize::from(rows) + 3, cols, 500);
            both.feed(&opened);
            for chunk in output.chunks(997) {
                alone.feed(chunk);
                both.feed(&passed(&mut dock, chunk));
                if dock.between() {
                    let rows = usize::from(rows);
                    assert_eq!(picture(&both, rows), picture(&alone, rows), "{name}");
                    assert_eq!(both.visible_lines()[rows..], lines(), "{name}");
                }
            }
            assert!(!dock.waits(), "{name}");
            assert_eq!(both.scrollback_len(), alone.scrollback_len(), "{name}");
            seen += 1;
        }
        assert!(seen > 40, "only {seen} recordings");
    }
}
