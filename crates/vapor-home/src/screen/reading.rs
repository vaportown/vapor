// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Text to read, and what somebody selects of it with the mouse.
//!
//! It works with the rows of the frame, so no part has to know about it. A row says in
//! [`Row::join`] how it goes on from the one above it, and [`Row::nth`] is its number among the
//! rows that scroll with it. So a selection stays in its column, reaches beyond the edge of it,
//! and a copy has the lines of the text, not those of the column.

use super::*;
use crate::layout::{Row, Spot, What};
use crate::select::{Grain, span, word_at};
use crate::view::{CellWidth, Join, letters};
use std::collections::BTreeMap;
use std::iter::repeat_n;

/// A letter of the text: the number of its row, and where in the words of the row it begins.
type Place = (usize, usize);

/// A row that was in view.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Said {
    words: String,
    join: Join,
    /// Where the words at the right end of the row begin. They are no part of a text that goes
    /// on in the next row.
    left: usize,
}

impl Said {
    fn of(row: &Row) -> Self {
        let words = words(row);
        let left = row.right.map(|right| letter(&words, right - row.start));
        let left = left.unwrap_or(words.len());
        Self {
            join: row.join,
            left,
            words,
        }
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
    /// The words of every row that was in view since the press.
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
        reading.see(frame);
        let (place, _) = reading.under(frame, cell)?;
        reading.held = reading.taken(place);
        reading.part = place..place;
        Some(reading)
    }

    /// Whether the row stands in the same column, or on the same tile.
    fn has(&self, row: &Row) -> bool {
        let tile = |(which, key): &(Which, String)| (*which, key) == (row.which, &row.key);
        (row.region, row.margins.from) == (self.region, self.from)
            && self.tile.as_ref().is_none_or(tile)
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

    /// Takes in the rows that are in view now.
    fn see(&mut self, frame: &Frame) {
        let rows: Vec<_> = self
            .in_view(frame)
            .map(|(nth, row)| (nth, Said::of(row)))
            .collect();
        self.rows.extend(rows);
        // A row can have fewer words than before.
        let fit = |(nth, at): Place| {
            let words = self.rows.get(&nth).map_or("", |said| &said.words);
            (nth, words.floor_char_boundary(at))
        };
        self.held = fit(self.held.start)..fit(self.held.end);
        self.part = fit(self.part.start)..fit(self.part.end);
    }

    /// The same in this frame, unless the selected words are gone, or those under the press.
    pub(super) fn into(mut self, frame: &Frame) -> Option<Self> {
        if !self.follows(frame) {
            return None;
        }
        self.see(frame);
        Some(self)
    }

    /// Follows the selected words to where they are now, or those that the press was on. Says
    /// whether they are still there. Other words of their rows may have changed.
    fn follows(&mut self, frame: &Frame) -> bool {
        let now: BTreeMap<_, _> = self
            .in_view(frame)
            .map(|(nth, row)| (nth, Said::of(row)))
            .collect();
        if now.is_empty() {
            return false;
        }
        let most = if self.still.is_some() {
            0
        } else {
            (self.rows.len() + now.len()) as isize
        };
        let by = (0..=most)
            .flat_map(|by| [by, -by])
            .find(|by| self.fits(&now, *by));
        let Some(by) = by else {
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
        true
    }

    fn fits(&self, now: &BTreeMap<usize, Said>, by: isize) -> bool {
        // Before the first step of a drag, this is about the row under the press.
        let whole = self.part.is_empty();
        let (from, to) = match whole {
            true => (self.held.start.0, self.held.start.0),
            false => (self.part.start.0, self.part.end.0),
        };
        let (mut seen, mut words) = (false, false);
        for (nth, was) in self.rows.range(from..=to) {
            let Some(at) = nth.checked_add_signed(by) else {
                return false;
            };
            let Some(is) = now.get(&at) else {
                continue;
            };
            let part = match whole {
                true => 0..was.left,
                false => self.selected(*nth, was),
            };
            let same = is.words.get(part.clone()) == Some(&was.words[part.clone()]);
            if !same || *nth > from && is.join != was.join {
                return false;
            }
            seen = true;
            words |= !was.words[part].trim().is_empty();
        }
        // Out of view, nobody can tell.
        words || by == 0 && (whole || !seen || self.text().is_empty())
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

    /// Only a column scrolls while somebody drags. A tile has no more than its own rows.
    pub(super) const fn scrolls(&self) -> bool {
        self.still.is_none() && self.tile.is_none()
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
        let Some(Said { words: here, .. }) = self.rows.get(&nth) else {
            return (nth, at)..(nth, at);
        };
        let at = here.floor_char_boundary(at);
        match self.grain {
            Grain::Letter => {
                let letter = letters(&here[at..]).next().map_or("", |(letter, _)| letter);
                (nth, at)..(nth, at + letter.len())
            }
            Grain::Line => {
                let (first, last) = self.run(nth, |join| join != Join::Line);
                (first, 0)..(last, self.rows[&last].words.len())
            }
            Grain::Word => {
                // A long path goes on in the next row.
                let (first, last) = self.run(nth, |join| join == Join::Word);
                let mut whole = String::new();
                let mut starts = Vec::new();
                for (n, Said { words, join, .. }) in self.rows.range(first..=last) {
                    let skip = if *n == first { 0 } else { hang(words, *join) };
                    starts.push((whole.len(), *n, skip));
                    whole.push_str(&words[skip..]);
                }
                let (start, _, skip) = starts[nth - first];
                let word = word_at(&whole, start + at.saturating_sub(skip));
                let place = |at: usize, row: usize| {
                    let (start, nth, skip) = starts[row];
                    (nth, at - start + skip)
                };
                let begins = starts.iter().rposition(|(start, ..)| *start <= word.start);
                let ends = starts.iter().rposition(|(start, ..)| *start < word.end);
                place(word.start, begins.unwrap_or(0))..place(word.end, ends.unwrap_or(0))
            }
        }
    }

    /// Selects what the press took, in this measure.
    pub(super) fn grab(&mut self, grain: Grain) {
        self.grain = grain;
        self.held = self.taken(self.held.start);
        self.part = self.held.clone();
    }

    /// Selects from the press up to this place. Back where the press was, nothing is selected.
    pub(super) fn reach(&mut self, to: Place) {
        if self.grain == Grain::Letter && to == self.held.start {
            self.part = to..to;
            return;
        }
        let (from, to) = span(&self.held, &self.taken(to));
        self.part = from.min(to)..from.max(to);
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
        let ends = nth < to && next != Some(Join::Word) && part.end == said.words.len();
        let end = cell(part.end).saturating_add(ends.into());
        let cells = cell(part.start)..end.min(row.margins.end());
        (!cells.is_empty()).then_some(cells)
    }

    /// The selected letters of one of the rows between the ends.
    fn selected(&self, nth: usize, said: &Said) -> Range<usize> {
        let Range { start, end } = &self.part;
        let from = if nth == start.0 { start.1 } else { 0 };
        let next = self.rows.get(&(nth + 1));
        let to = if nth == end.0 {
            end.1
        } else if next.is_some_and(|next| next.join != Join::Line) {
            said.left
        } else {
            said.words.len()
        };
        from.max(hang(&said.words, said.join)).min(to)..to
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

/// The blanks at the start of a row that only show that a line goes on there.
fn hang(words: &str, join: Join) -> usize {
    match join {
        Join::Line => 0,
        Join::Space | Join::Word => words.len() - words.trim_start_matches(' ').len(),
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
    spot.tap.is_none() && matches!(&spot.what, What::Words(text, _) if says(text.as_str()))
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
            What::Bar { .. } | What::Curve(_) | What::Mark(_) | What::Switch { .. } => {
                words.extend(repeat_n(' ', spot.width.into()));
            }
        }
        at = spot.x.saturating_add(spot.width);
    }
    words
}
