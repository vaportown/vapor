// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Text to read, and what somebody selects of it with the mouse.
//!
//! It works with the rows of the frame, so no part has to know about it. A row says in
//! [`Row::join`] how it goes on from the one above it, and [`Row::nth`] is its number among the
//! rows that scroll with it. [`Row::text`] tells its words from a label and from what stands at
//! the right end, and [`Row::beyond`] has the rows out of view that its line goes on in. So a
//! selection stays in its column, reaches beyond the edge of it, and a copy has the lines of the
//! text, not those of the column.

use super::*;
use crate::layout::{Row, Spot, What};
use crate::select::{Grain, span, word_at};
use crate::view::{CellWidth, Join, letters};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::iter::repeat_n;

/// A letter of the text: the number of its row, and where in the words of the row it begins.
type Place = (usize, usize);

/// Selected words are looked for in so many places, from where they were outwards.
const NEAR: usize = 20;

/// A row of the text: one that was in view, or one out of view that its line goes on in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Said {
    words: String,
    join: Join,
    /// Where its own text stands: after a label or the blanks that only show that a line goes
    /// on, and before what stands at the right end.
    text: Range<usize>,
}

impl Said {
    fn of(row: &Row) -> Self {
        let words = words(row);
        let at = |col: u16| letter(&words, col.saturating_sub(row.start));
        let (from, to) = (at(row.text.start), at(row.text.end));
        let own = words[from..to].trim_end_matches(' ');
        let hang = match row.join {
            Join::Line => 0,
            Join::Space | Join::Word => own.len() - own.trim_start_matches(' ').len(),
        };
        let text = from + hang..from + own.len();
        Self {
            join: row.join,
            text,
            words,
        }
    }

    /// Where a selection begins that comes from the row above. A label belongs to it, and the
    /// blanks in the place of one don't.
    fn begins(&self) -> usize {
        match self.words[..self.text.start].trim() {
            "" => self.text.start,
            _ => 0,
        }
    }

    /// The label, or what stands at the right end, if this place is in it. The gap between them
    /// counts as text.
    fn beside(&self, at: usize) -> Option<Range<usize>> {
        let parts = [0..self.text.start, self.text.end..self.words.len()];
        parts.into_iter().find_map(|part| {
            let words = &self.words[part.clone()];
            let from = part.start + words.len() - words.trim_start().len();
            let to = part.start + words.trim_end().len();
            (from..to).contains(&at).then_some(from..to)
        })
    }
}

#[derive(Debug)]
pub(super) struct Reading {
    region: Region,
    /// Where its column begins.
    from: u16,
    /// Each tile is a text of its own.
    tile: Option<(Which, String)>,
    /// Rows without a number stand still. They belong together when they are under each other.
    still: Option<Range<u16>>,
    /// Every row that was in view since the press.
    rows: BTreeMap<usize, Said>,
    grain: Grain,
    /// What the press took. A drag goes on from there.
    held: Range<Place>,
    part: Range<Place>,
}

impl Reading {
    /// The text under this cell. Nothing of it is selected yet.
    pub(super) fn new(frame: &Frame, cell: (u16, u16)) -> Option<Self> {
        let row = &frame.rows[frame.at(cell.0, cell.1)?];
        // A row of buttons is no text. Neither is an empty one that doesn't scroll with any.
        let buttons = row.spots.iter().any(|spot| spot.tap.is_some());
        if (buttons || row.nth.is_none()) && !row.spots.iter().any(is_text) {
            return None;
        }
        let mut reading = Self {
            region: row.region,
            from: row.margins.from,
            tile: (row.region == Region::Tiles).then(|| (row.which, row.key.clone())),
            still: None,
            rows: BTreeMap::new(),
            grain: Grain::Letter,
            held: Range::default(),
            part: Range::default(),
        };
        if row.nth.is_none() {
            let beside = |y: &u16| {
                let mut rows = frame.rows.iter();
                rows.any(|other| other.y == *y && reading.has(other) && other.nth.is_none())
            };
            let first = (0..row.y).rev().take_while(beside).last();
            let last = (row.y..).take_while(beside).last();
            reading.still = Some(first.unwrap_or(row.y)..last.unwrap_or(row.y) + 1);
        }
        let now = reading.said(frame);
        reading.see(now);
        let (place, _) = reading.under(frame, cell)?;
        reading.held = reading.taken(place);
        reading.part = place..place;
        Some(reading)
    }

    /// Whether both began on the same words.
    pub(super) fn begins_as(&self, other: &Self) -> bool {
        self.rows.get(&self.part.start.0) == other.rows.get(&other.part.start.0)
    }

    /// Whether the row stands in the same column, or on the same tile, wherever that is.
    fn has(&self, row: &Row) -> bool {
        match &self.tile {
            Some((which, key)) => (row.region, row.which, &row.key) == (self.region, *which, key),
            None => (row.region, row.margins.from) == (self.region, self.from),
        }
    }

    /// The rows of this text in the frame, from top to bottom, with their numbers.
    fn in_view<'a>(&'a self, frame: &'a Frame) -> impl Iterator<Item = (usize, &'a Row)> {
        let rows = frame.rows.iter().filter(|row| self.has(row));
        rows.filter_map(|row| Some((self.nth(row)?, row)))
    }

    fn nth(&self, row: &Row) -> Option<usize> {
        match &self.still {
            Some(still) => still
                .contains(&row.y)
                .then_some(row.y.into())
                .filter(|_| row.nth.is_none()),
            None => row.nth,
        }
    }

    /// The same rows, and those out of view that their lines go on in.
    fn said(&self, frame: &Frame) -> BTreeMap<usize, Said> {
        let rows = self.in_view(frame).flat_map(|(nth, row)| {
            let beyond = row.beyond.iter();
            let beyond = beyond.filter_map(|row| Some((row.nth?, Said::of(row))));
            beyond.chain([(nth, Said::of(row))])
        });
        rows.collect()
    }

    /// Takes these rows in.
    fn see(&mut self, now: BTreeMap<usize, Said>) {
        self.rows.extend(now);
        // A row can have fewer words than before.
        let fit = |(nth, at): Place| {
            let words = self.rows.get(&nth).map_or("", |said| &said.words);
            (nth, words.floor_char_boundary(at))
        };
        self.held = fit(self.held.start)..fit(self.held.end);
        self.part = fit(self.part.start)..fit(self.part.end);
    }

    /// Follows the selected words to where they are in this frame. Before the first step of a
    /// drag, those are the words of the row under the press. The rest of the text may have
    /// changed. When the words are gone, this says false and leaves everything as it was.
    pub(super) fn follow(&mut self, frame: &Frame) -> bool {
        let now = self.said(frame);
        if now.is_empty() {
            return false;
        }
        let changed = |(nth, is): (&usize, &Said)| self.rows.get(nth).is_some_and(|was| was != is);
        let most = if self.still.is_none() && now.iter().any(changed) {
            (self.rows.len() + now.len()).max(1_000) as isize
        } else {
            0
        };
        // The same words can come again nearby, as a closing brace does. The rows around them
        // tell which ones these are.
        let same = |by: isize| {
            let was = |nth: &usize| self.rows.get(&nth.checked_add_signed(-by)?);
            now.iter().filter(|(nth, is)| was(nth) == Some(*is)).count()
        };
        let shifts = (0..=most).flat_map(|by| [by, -by]);
        let fitting = shifts.filter(|by| self.fits(&now, *by)).take(NEAR);
        let Some(by) = fitting.min_by_key(|by| Reverse(same(*by))) else {
            return false;
        };
        if by != 0 {
            let moved = |nth: usize| nth.saturating_add_signed(by);
            let rows = std::mem::take(&mut self.rows).into_iter();
            self.rows = rows
                .filter_map(|(nth, said)| Some((nth.checked_add_signed(by)?, said)))
                .collect();
            for part in [&mut self.held, &mut self.part] {
                (part.start.0, part.end.0) = (moved(part.start.0), moved(part.end.0));
            }
        }
        self.see(now);
        true
    }

    /// Whether the words can stand this many rows further down. The rows in view tell.
    fn fits(&self, now: &BTreeMap<usize, Said>, by: isize) -> bool {
        let whole = self.part.is_empty();
        let (from, to) = match whole {
            true => (self.held.start.0, self.held.start.0),
            false => (self.part.start.0, self.part.end.0),
        };
        let moved = |nth: usize| nth.checked_add_signed(by);
        let (Some(first), Some(last)) = (moved(from), moved(to)) else {
            return false;
        };
        let mut words = false;
        for (at, is) in now.range(first..=last) {
            let nth = at.wrapping_add_signed(-by);
            let Some(was) = self.rows.get(&nth) else {
                continue;
            };
            // A row that is selected to its end must not have more words now.
            let of = |said: &'_ Said| match whole {
                true => 0..was.text.end,
                false => {
                    // What stands at the right end, such as an age, can change by itself.
                    let part = self.selected(nth, said);
                    let own = part.start..part.end.min(said.text.end);
                    if own.is_empty() { part } else { own }
                }
            };
            let part = of(was);
            let same = is.words.get(of(is)) == Some(&was.words[part.clone()]);
            if !same || nth > from && is.join != was.join {
                return false;
            }
            words |= !was.words[part].trim().is_empty();
        }
        // Blank or out of view, they are taken to be where they were.
        words || by == 0
    }

    /// The place under this cell, and how many rows beyond the first or the last one it is.
    pub(super) fn under(&self, frame: &Frame, (col, y): (u16, u16)) -> Option<(Place, i32)> {
        let end = |nth| (nth, self.rows.get(&nth).map_or(0, |said| said.words.len()));
        let mut above = None;
        for (nth, row) in self.in_view(frame) {
            if row.y == y {
                return Some(((nth, letter(&words(row), col.saturating_sub(row.start))), 0));
            }
            if row.y > y {
                return Some(match above {
                    None => ((nth, 0), i32::from(y) - i32::from(row.y)),
                    Some((nth, _)) => (end(nth), 0),
                });
            }
            above = Some((nth, row.y));
        }
        above.map(|(nth, last)| (end(nth), i32::from(y - last)))
    }

    /// Its rows have no numbers, as a heading or the last row.
    pub(super) const fn stands_still(&self) -> bool {
        self.still.is_some()
    }

    /// How far a drag may scroll at once, so that a low pane skips no row. A tile has no more
    /// than its own rows.
    pub(super) fn scrolls(&self, frame: &Frame) -> usize {
        if self.still.is_none() && self.tile.is_none() {
            self.in_view(frame).count()
        } else {
            0
        }
    }

    /// The rows around this one, as long as each of them goes on from the one above it.
    fn run(&self, nth: usize, goes_on: impl Fn(Join) -> bool) -> (usize, usize) {
        let on = |nth: &usize| self.rows.get(nth).is_some_and(|said| goes_on(said.join));
        let mut first = nth;
        while on(&first) && first > 0 && self.rows.contains_key(&(first - 1)) {
            first -= 1;
        }
        (first, (nth + 1..).take_while(on).last().unwrap_or(nth))
    }

    /// The letter, the word, or the line at this place.
    fn taken(&self, (nth, at): Place) -> Range<Place> {
        let Some(said) = self.rows.get(&nth) else {
            return (nth, at)..(nth, at);
        };
        let at = said.words.floor_char_boundary(at);
        if self.grain == Grain::Letter {
            let letter = letters(&said.words[at..]).next();
            let len = letter.map_or(0, |(letter, _)| letter.len());
            return (nth, at)..(nth, at + len);
        }
        // A label doesn't go on in the next row, and neither does what stands at the right end.
        if let Some(part) = said.beside(at) {
            let word = match self.grain {
                Grain::Line => 0..part.len(),
                _ => word_at(&said.words[part.clone()], at - part.start),
            };
            return (nth, part.start + word.start)..(nth, part.start + word.end);
        }
        if self.grain == Grain::Line {
            let (first, last) = self.run(nth, |join| join != Join::Line);
            return (first, self.rows[&first].text.start)..(last, self.rows[&last].text.end);
        }
        // A long path goes on in the next row.
        let (first, last) = self.run(nth, |join| join == Join::Word);
        let mut whole = String::new();
        let mut starts = Vec::new();
        for (nth, Said { words, text, .. }) in self.rows.range(first..=last) {
            starts.push((whole.len(), *nth, text.start));
            whole.push_str(&words[text.clone()]);
        }
        let (start, ..) = starts[nth - first];
        let Range { start: from, end } = said.text;
        let word = word_at(&whole, start + at.clamp(from, end) - from);
        let place = |at: usize, row: Option<usize>| {
            let (start, nth, from) = starts[row.unwrap_or(0)];
            (nth, at - start + from)
        };
        let begins = starts.iter().rposition(|(start, ..)| *start <= word.start);
        let ends = starts.iter().rposition(|(start, ..)| *start < word.end);
        place(word.start, begins)..place(word.end, ends)
    }

    /// Selects what the press took, in this measure.
    pub(super) fn grab(&mut self, grain: Grain) {
        self.grain = grain;
        self.held = self.taken(self.held.start);
        self.part = self.held.clone();
    }

    /// Selects from the press up to this place, and says whether that is another part than
    /// before. Back where the press was, nothing is selected.
    pub(super) fn reach(&mut self, to: Place) -> bool {
        let part = if self.grain == Grain::Letter && to == self.held.start {
            to..to
        } else {
            let (from, to) = span(&self.held, &self.taken(to));
            from.min(to)..from.max(to)
        };
        let other = part != self.part;
        self.part = part;
        other
    }

    /// Whether anything is selected, be it a blank.
    pub(super) fn selects(&self) -> bool {
        !self.part.is_empty()
    }

    /// Marks the selected cells in the frame, and only those.
    pub(super) fn show(&self, frame: &mut Frame) {
        for row in &mut frame.rows {
            let nth = self.nth(row).filter(|_| self.has(row));
            row.selected = nth.and_then(|nth| self.cells(nth, row));
        }
    }

    fn cells(&self, nth: usize, row: &Row) -> Option<Range<u16>> {
        let (from, to) = (self.part.start.0, self.part.end.0);
        if !self.selects() || !(from..=to).contains(&nth) {
            return None;
        }
        let said = self.rows.get(&nth)?;
        let part = self.selected(nth, said);
        let cell = |at: usize| row.start.saturating_add(said.words[..at].width() as u16);
        // The end of a line, or the space there, is one cell. So an empty line shows, too.
        let next = self.rows.get(&(nth + 1)).map(|said| said.join);
        let ends = nth < to && next != Some(Join::Word);
        let end = cell(part.end).saturating_add(ends.into());
        let cells = cell(part.start)..end.min(row.margins.end());
        (!cells.is_empty()).then_some(cells)
    }

    /// The selected letters of one of the rows between the ends. What stands at the right end of
    /// a row is no part of a line that goes on in the next one.
    fn selected(&self, nth: usize, said: &Said) -> Range<usize> {
        let Range { start, end } = &self.part;
        let from = if nth == start.0 { start.1 } else { 0 };
        let next = self.rows.get(&(nth + 1));
        let to = if nth == end.0 {
            end.1
        } else if next.is_some_and(|next| next.join != Join::Line) {
            said.text.end
        } else {
            said.words.trim_end_matches(' ').len()
        };
        from.max(said.begins()).min(to)..to
    }

    /// The selected text. Without a row that was never in view, there is none.
    pub(super) fn text(&self) -> String {
        let (from, to) = (self.part.start.0, self.part.end.0);
        let mut text = String::new();
        for nth in from..=to {
            let Some(said) = self.rows.get(&nth) else {
                return String::new();
            };
            if nth > from && said.join != Join::Word {
                // Blanks at the end of a row are a matter of its column.
                text.truncate(text.trim_end_matches(' ').len());
                text.push(if said.join == Join::Line { '\n' } else { ' ' });
            }
            text.push_str(&said.words[self.selected(nth, said)]);
        }
        // Blank rows around the words are a matter of the layout. The first line keeps its indent.
        let text = text.trim_end();
        let blank = text.len() - text.trim_start().len();
        let first = text[..blank].rfind('\n').map_or(0, |line| line + 1);
        text[first..].to_owned()
    }
}

/// Whether this cell of the row belongs to its words. The others are buttons and empty space.
pub(super) fn is_word(row: &Row, col: u16) -> bool {
    let mut spots = row.spots.iter().filter(|spot| is_text(spot));
    spots.any(|spot| (spot.x..spot.x.saturating_add(spot.width)).contains(&col))
}

/// Words that are no button. A sign between two buttons is none either.
fn is_text(spot: &Spot) -> bool {
    let says = |text: &str| text.chars().any(char::is_alphanumeric);
    spot.tap
        .as_ref()
        .is_some_and(crate::markdown::WebLink::is_tap)
        || spot.tap.is_none() && matches!(&spot.what, What::Words(text, _) if says(text.as_str()))
}

/// Where the letter in this cell begins.
fn letter(words: &str, cell: u16) -> usize {
    let mut used = 0;
    let mut at = 0;
    for (letter, cells) in letters(words) {
        used += cells;
        if used > cell.into() {
            break;
        }
        at += letter.len();
    }
    at
}

/// The words of a row, with a blank for each cell of what isn't one, such as a bar.
fn words(row: &Row) -> String {
    let mut words = String::new();
    let mut at = row.start;
    for spot in &row.spots {
        words.extend(repeat_n(' ', spot.x.saturating_sub(at).into()));
        match &spot.what {
            What::Words(text, _) => words.push_str(text.as_str()),
            What::Keycap(label) => {
                words.push(' ');
                words.push_str(label.as_str());
                words.push(' ');
            }
            // A chart says a number above its line.
            What::Curve(slice) => {
                let label = slice
                    .label()
                    .map(|(at, says)| " ".repeat(at.into()) + &says);
                let label = label.unwrap_or_default();
                words.push_str(&format!("{label:0$.0$}", spot.width.into()));
            }
            What::Bar { .. } | What::Mark(_) | What::Switch { .. } | What::Preview(_) => {
                words.extend(repeat_n(' ', spot.width.into()));
            }
        }
        at = spot.x.saturating_add(spot.width);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Margins, text};
    use crate::view::{Line, Piece, Tone};

    /// A page of 40 cells with these rows, from the top. A number in front is a label. `+` or `/`
    /// says that the line of the row above goes on, after a space or inside a word.
    fn page(all: &[&str]) -> Frame {
        let line = |nth: usize| {
            let row = all[nth];
            let (join, row) = match row.chars().next() {
                Some('+') => (Join::Space, &row[1..]),
                Some('/') => (Join::Word, &row[1..]),
                _ => (Join::Line, row),
            };
            let (row, age) = row.split_once(" | ").unwrap_or((row, ""));
            let digits = row.bytes().take_while(u8::is_ascii_digit).count();
            let (label, row) = row.split_at(if digits > 0 { digits + 2 } else { 0 });
            let words = |text: &str| Piece::new(Tone::Text, text);
            let label = (digits > 0).then(|| words(label));
            let labels = usize::from(label.is_some());
            let left = label.into_iter().chain([words(row)]).collect();
            let right = (!age.is_empty()).then(|| words(age));
            Line::new("", left)
                .right(right.into_iter().collect())
                .joined(join)
                .labelled(labels)
        };
        let mut frame = Frame::empty(40);
        for (y, line) in (0..).zip(text(0, all.len(), all.len(), line)) {
            frame.foot(Region::Main, Margins::of(40), y, (Which::Sessions, line));
        }
        frame
    }

    /// The cell of the first letter of these words, and that of the last one.
    fn cells(page: &Frame, y: u16, find: &str) -> [(u16, u16); 2] {
        let row = &page.rows[usize::from(y)];
        let words = words(row);
        let at = words.find(find).unwrap();
        let from = row.start + words[..at].width() as u16;
        [(from, y), (from + find.width() as u16 - 1, y)]
    }

    fn clicked(page: &Frame, y: u16, find: &str, grain: Grain) -> Reading {
        let mut reading = Reading::new(page, cells(page, y, find)[0]).unwrap();
        reading.grab(grain);
        reading
    }

    fn dragged(page: &Frame, from: (u16, &str), to: (u16, &str)) -> Reading {
        let mut reading = Reading::new(page, cells(page, from.0, from.1)[0]).unwrap();
        let (to, _) = reading.under(page, cells(page, to.0, to.1)[1]).unwrap();
        assert!(reading.reach(to));
        assert!(!reading.reach(to), "the same place again changes nothing");
        reading
    }

    /// The numbers of the rows that show the highlight.
    fn lit(reading: &Reading, page: &mut Frame) -> Vec<usize> {
        reading.show(page);
        let rows = page.rows.iter().filter(|row| row.selected.is_some());
        rows.filter_map(|row| row.nth).collect()
    }

    // [screen.select]
    #[test]
    fn a_line_has_neither_its_label_nor_the_age_beside_it() {
        let page = page(&[
            "1  Fix the upload | 2h",
            "+   test, then the para",
            "/   chute | 3h",
            "2  Next",
            "",
            "  Indented",
        ]);
        let line = "Fix the upload test, then the parachute";
        for (y, find, word) in [
            (0, "upload", "upload"),
            (1, "test", "test"),
            (1, "para", "parachute"),
            (2, "chute", "parachute"),
        ] {
            assert_eq!(clicked(&page, y, find, Grain::Line).text(), line, "{find}");
            assert_eq!(clicked(&page, y, find, Grain::Word).text(), word, "{find}");
        }
        // The label and the age are lines of their own.
        for (y, find) in [(0, "1"), (0, "2h"), (2, "3h"), (3, "2")] {
            for grain in [Grain::Line, Grain::Word] {
                assert_eq!(clicked(&page, y, find, grain).text(), find);
            }
        }
        // The gap before the age belongs to the line.
        let [(col, y), _] = cells(&page, 0, "2h");
        let mut reading = Reading::new(&page, (col - 2, y)).unwrap();
        reading.grab(Grain::Line);
        assert_eq!(reading.text(), line);
        let indented = clicked(&page, 5, "Indented", Grain::Line);
        assert_eq!(indented.text(), "  Indented");
    }

    // [screen.select]
    #[test]
    fn a_drag_takes_the_labels_that_it_passes_and_no_age_inside_a_line() {
        let page = page(&[
            "1  Fix the upload | 2h",
            "+   test first",
            "2  Next",
            "3  Last | 4h",
        ]);
        for (from, to, text) in [
            ((0, "Fix"), (0, "the"), "Fix the"),
            ((0, "upload"), (1, "test"), "upload test"),
            ((1, "test"), (0, "Fix"), "Fix the upload t"),
            ((0, "upload"), (2, "Next"), "upload test first\n2  Next"),
            ((2, "2"), (3, "Last"), "2  Next\n3  Last"),
        ] {
            let to = match from.0 > to.0 {
                // The other way round, the first letter counts.
                true => (to.0, &to.1[..1]),
                false => to,
            };
            assert_eq!(dragged(&page, from, to).text(), text);
        }
    }

    // [screen.select]
    #[test]
    fn a_highlight_finds_its_own_row_among_equal_ones() {
        let code = [
            "fn a() {", "  one()", "}", "fn b() {", "  two()", "}", "fn c() {", "  two()", "}",
        ];
        let before = page(&code);
        let above = ["fn z() {", "  two()", "}"];
        let more = [&above[..], &code[..]].concat();
        let fewer = &code[3..];
        for (nth, words) in [(2, "}"), (5, "}"), (4, "two()"), (7, "two()"), (8, "}")] {
            let mut reading = clicked(&before, nth, words, Grain::Line);
            let nth = usize::from(nth);
            assert!(reading.follow(&before));
            assert_eq!(lit(&reading, &mut before.clone()), [nth]);
            let mut page = page(&more);
            assert!(reading.follow(&page));
            assert_eq!(lit(&reading, &mut page), [nth + 3]);
            // The rows above it go, too.
            let mut page = self::page(fewer);
            if nth >= 3 {
                assert!(reading.follow(&page));
                assert_eq!(lit(&reading, &mut page), [nth - 3]);
            }
        }
    }

    // [screen.select]
    #[test]
    fn a_highlight_without_its_words_is_left_as_it_was() {
        let before = page(&["One", "Two words", "", "", "Three"]);
        let mut reading = dragged(&before, (1, "Two"), (4, "Three"));
        let kept = (reading.held.clone(), reading.part.clone());
        for other in [
            &["One", "Two letters", "", "", "Three"][..],
            &["One", "Two words more", "", "", "Three"],
            &["One", "+Two words", "+", "", "Three"],
            &["One", "Two words", "", "Three"],
            &[],
        ] {
            assert!(!reading.follow(&page(other)), "{other:?}");
            assert_eq!((reading.held.clone(), reading.part.clone()), kept);
            assert_eq!(reading.text(), "Two words\n\n\nThree");
        }
        // Words beside them can be others.
        assert!(reading.follow(&page(&["Zero", "Two words", "", "", "Three | 1m"])));
        // Blank rows have no words to look for. They stay where they are.
        let mut blank = Reading::new(&before, (2, 2)).unwrap();
        assert!(blank.reach((3, 0)) && blank.selects());
        assert!(blank.follow(&page(&["Zero", "One", "", "", "Three"])));
        assert_eq!((blank.part.start.0, blank.text().as_str()), (2, ""));
    }

    // [screen.select]
    #[test]
    fn rows_that_stand_still_keep_their_highlight_in_place() {
        let still = |all: &[&str]| {
            let mut frame = page(all);
            frame.rows.iter_mut().for_each(|row| row.nth = None);
            frame
        };
        let mut reading = dragged(&still(&["One", "Two"]), (0, "One"), (0, "One"));
        assert!(!reading.follow(&still(&["Zero", "One"])));
        assert!(reading.follow(&still(&["One", "Three"])));
    }

    // [screen.select] [screen.rows]
    #[test]
    fn a_tile_keeps_its_highlight_in_another_column() {
        let tile = |column: u16, key: &str| {
            let mut frame = Frame::empty(80);
            let margins = Margins::around(0, 30).column(column);
            let line = Line {
                nth: Some(0),
                ..Line::new(key, vec![Piece::new(Tone::Text, "Fix the upload")])
            };
            frame.foot(Region::Tiles, margins, 4, (Which::Sessions, line));
            frame
        };
        let first = tile(0, "s1");
        let mut reading = Reading::new(&first, (first.rows[0].start, 4)).unwrap();
        reading.grab(Grain::Word);
        let mut moved = tile(1, "s1");
        assert_ne!(moved.rows[0].margins, first.rows[0].margins);
        assert!(reading.follow(&moved));
        assert_eq!(lit(&reading, &mut moved), [0]);
        assert!(!reading.follow(&tile(0, "s2")), "another tile stands there");
    }
}
