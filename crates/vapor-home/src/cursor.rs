// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The text cursor, words, and undo, for every field that takes text.
//!
//! Offer a key to [`Field::key`] first. It says whether the field used the key. Draw
//! [`Field::lines`], and give a tap on them to [`Field::tap`] from `Part::tap_at`.
//!
//! A long paste shows as a short label, while the text keeps every letter of it. The cursor
//! stands only where a person would put it: never inside a letter made of several code
//! points, and never inside a folded paste.

use crate::view::{Code, Cx, FIELD, Key, Line, Piece, Tap, Tone};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::VecDeque, mem, ops::Range};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

/// The daemon takes no longer prompt.
const MOST: usize = 1 << 20;
/// A paste this long, or with this many lines, shows as a label.
const FOLD_LETTERS: usize = 1_000;
const FOLD_LINES: usize = 10;
const STEPS: usize = 200;
const STEP_BYTES: usize = 8 << 20;
/// After about this many bytes a line begins a new row, so that a key only wraps what is near
/// the cursor, also in a paste without a line end.
const PIECE: usize = 4 << 10;

/// What a key did to a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typed {
    /// The field has no use for this key.
    Pass,
    /// The cursor moved, or had nowhere to go.
    Moved,
    /// The text changed.
    Changed,
}

/// A place that takes text.
#[derive(Debug, Clone, Default)]
pub struct Field {
    all: Bit,
    /// Where the cursor stands, in bytes from the start of the text.
    at: usize,
    one_line: bool,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    /// The column that Up and Down aim for.
    column: Option<usize>,
    /// Words that may still change, which are dim. Only a copy from [`Field::with`] has any.
    soft: Range<usize>,
    /// How often the text has changed, so that others can tell whether it did.
    changes: u64,
}

/// Text, and the parts of it that show as a label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Bit {
    text: String,
    #[serde(default)]
    folds: Vec<Range<usize>>,
}

impl Bit {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            folds: Vec::new(),
        }
    }
}

/// One change: `new` took the place of `old` at `start`.
#[derive(Debug, Clone)]
struct Step {
    start: usize,
    old: Bit,
    new: Bit,
    before: usize,
    after: usize,
    /// The next letter may join this step.
    typing: bool,
}

impl Step {
    /// Letters typed one after another undo together, a word at a time. So do letters
    /// deleted one after another.
    fn join(&mut self, next: &Self) -> bool {
        if !(self.typing && next.typing && self.after == next.before) {
            return false;
        }
        let space = |c: Option<char>| c.is_some_and(char::is_whitespace);
        if self.old.text.is_empty()
            && next.old.text.is_empty()
            && self.start + self.new.text.len() == next.start
            && (!space(self.new.text.chars().next_back()) || space(next.new.text.chars().next()))
        {
            self.new.text.push_str(&next.new.text);
        } else if self.new.text.is_empty()
            && next.new.text.is_empty()
            && next.start + next.old.text.len() == self.start
        {
            self.old.text.insert_str(0, &next.old.text);
            self.start = next.start;
        } else {
            return false;
        }
        self.after = next.after;
        true
    }

    fn bytes(&self) -> usize {
        self.old.text.len() + self.new.text.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Letter,
    Space,
    /// The end of a line.
    Break,
    Fold,
}

/// What stands between two places of the cursor.
#[derive(Debug, Clone)]
struct Unit<'a> {
    at: usize,
    shown: Cow<'a, str>,
    cells: usize,
    kind: Kind,
}

/// Some rows of the text, with the row and the column of the cursor among them.
struct Near<'a> {
    rows: Vec<Vec<Unit<'a>>>,
    row: usize,
    col: usize,
    /// The text ends with them.
    ends: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chunk {
    Space,
    Word,
    Signs,
    Fold,
}

impl Chunk {
    fn of(text: &str) -> Self {
        if text.chars().all(char::is_whitespace) {
            Self::Space
        } else if text.chars().any(char::is_alphanumeric) {
            Self::Word
        } else {
            Self::Signs
        }
    }
}

/// The last cell of a row stays free, so that the cursor can stand after the last letter.
fn room(cx: &Cx) -> usize {
    usize::from(cx.width).saturating_sub(1).max(1)
}

fn label(text: &str) -> String {
    match text.lines().count() {
        0 | 1 => format!("[paste · {} letters]", text.chars().count()),
        lines => format!("[paste · {lines} lines]"),
    }
}

/// How many bytes two texts share before they first differ.
fn shared<'a>(pairs: impl Iterator<Item = (&'a u8, &'a u8)>) -> usize {
    pairs.take_while(|(a, b)| a == b).count()
}

impl Field {
    /// A field for a search or a name. A line end in a paste becomes a space.
    pub fn one_line() -> Self {
        Self {
            one_line: true,
            ..Self::default()
        }
    }

    pub fn text(&self) -> &str {
        &self.all.text
    }

    pub fn is_empty(&self) -> bool {
        self.all.text.is_empty()
    }

    /// Where the cursor stands, in bytes from the start of the text.
    pub fn at(&self) -> usize {
        self.at
    }

    /// Puts the cursor after the last letter.
    pub fn move_to_end(&mut self) {
        self.at = self.all.text.len();
        self.column = None;
    }

    /// Another number after each change that isn't an undo.
    pub(crate) fn changes(&self) -> u64 {
        self.changes
    }

    /// Puts text at the cursor. False, and no change, when it doesn't fit.
    pub fn insert(&mut self, text: &str) -> bool {
        let text = self.clean(text);
        text.is_empty() || self.change(self.at..self.at, Bit::plain(text), false)
    }

    /// Puts pasted text at the cursor, and folds it when it is long.
    pub fn paste(&mut self, text: &str) -> bool {
        let text = self.clean(text);
        let long = text.len() >= FOLD_LETTERS && text.chars().count() >= FOLD_LETTERS;
        let mut folds = Vec::new();
        if !self.one_line && (long || text.lines().count() >= FOLD_LINES) {
            folds.push(0..text.len());
        }
        text.is_empty() || self.change(self.at..self.at, Bit { text, folds }, false)
    }

    /// Puts an earlier prompt in place of everything, as one step to undo. Of a long one, the
    /// first line tells which one it is, and the rest is folded.
    pub(crate) fn recall(&mut self, text: &str) -> bool {
        let text = self.clean(text);
        let mut folds = Vec::new();
        if text.len() >= FOLD_LETTERS || text.lines().count() >= FOLD_LINES {
            let rest = text.find('\n').map_or(0, |end| end + 1);
            let shown = rest <= FOLD_LETTERS && rest < text.len();
            folds.push(if shown { rest } else { 0 }..text.len());
        }
        self.change(0..self.all.text.len(), Bit { text, folds }, false)
    }

    /// Makes the text read `text`. Folds outside the part that differs stay folded.
    pub fn set(&mut self, text: &str) -> bool {
        let new = self.clean(text);
        let old = &self.all.text;
        if new == *old {
            return true;
        }
        let mut start = shared(old.as_bytes().iter().zip(new.as_bytes()));
        while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
            start -= 1;
        }
        start = self.fold_around(start).map_or(start, |f| f.start);
        // The end must not reach back over the shared start.
        let most = old.len().min(new.len()) - start;
        let backward = new.as_bytes().iter().rev();
        let mut tail = shared(old.as_bytes().iter().rev().zip(backward)).min(most);
        while !old.is_char_boundary(old.len() - tail) || !new.is_char_boundary(new.len() - tail) {
            tail -= 1;
        }
        let mut end = old.len() - tail;
        end = self.fold_around(end).map_or(end, |f| f.end);
        let new_end = new.len() - (old.len() - end);
        self.change(start..end, Bit::plain(&new[start..new_end]), false)
    }

    /// Empties the field and gives its text. Undo brings it back.
    pub fn take(&mut self) -> String {
        let text = self.all.text.clone();
        if !text.is_empty() {
            self.change(0..text.len(), Bit::default(), false);
        }
        text
    }

    /// Puts `text` in place of a part. The part must not cut a fold or a letter in two.
    pub(crate) fn replace(&mut self, part: Range<usize>, text: &str) -> bool {
        self.change(part, Bit::plain(text), false)
    }

    /// The same, and the cursor stays at its letter, because the person went on writing.
    pub(crate) fn mend(&mut self, part: Range<usize>, text: &str) -> bool {
        let at = self.at;
        let fits = self.replace(part.clone(), text);
        if fits && at <= part.start {
            self.at = at;
        } else if fits && at >= part.end {
            self.at = at - part.len() + text.len();
        }
        fits
    }

    /// Makes the text read `text` again, with the cursor where it was then.
    pub(crate) fn go_back(&mut self, text: &str, at: usize) {
        if self.set(text) {
            self.at = self.settle(at);
        }
    }

    /// Puts what [`Field::save`] gave in place of everything, as one step to undo.
    pub(crate) fn bring(&mut self, saved: serde_json::Value) {
        let mut other = Self::default();
        other.restore(saved);
        let Self { all, at, .. } = other;
        if self.change(0..self.all.text.len(), all, false) {
            self.at = at;
        }
    }

    /// Whether a folded paste holds the letter at this place.
    pub(crate) fn folded(&self, at: usize) -> bool {
        self.fold_with(at).is_some()
    }

    /// `cx` is the one that the field is drawn with.
    pub fn key(&mut self, key: Key, cx: &Cx) -> Typed {
        let (ctrl, alt, shift) = (key.ctrl, key.alt, key.shift);
        let word = ctrl || alt;
        let aim = self.column.take();
        let to = match key.code {
            Code::Char('j') if ctrl => return self.type_in("\n"),
            Code::Enter if shift || alt => return self.type_in("\n"),
            Code::Char('y') if ctrl => return self.redo(),
            Code::Char('z' | 'Z') if ctrl && shift => return self.redo(),
            Code::Char('z') if ctrl => return self.undo(),

            Code::Backspace if word => return self.delete(self.word(false), false),
            Code::Char('w') if ctrl => return self.delete(self.word(false), false),
            Code::Delete if word => return self.delete(self.word(true), false),
            Code::Char('d') if alt => return self.delete(self.word(true), false),
            // Ctrl+Backspace arrives as Ctrl+H from a terminal without the newer key codes.
            Code::Char('h') if ctrl => return self.delete(self.step(false), true),
            Code::Backspace => return self.delete(self.step(false), true),
            Code::Delete => return self.delete(self.step(true), false),
            // At the edge of a line these take the line end too, so that repeating them
            // clears the whole prompt.
            Code::Char(c @ ('u' | 'k')) if ctrl => {
                let right = c == 'k';
                let edge = self.edge(right);
                let to = if edge == self.at {
                    self.step(right)
                } else {
                    edge
                };
                return self.delete(to, false);
            }

            Code::Char('a') if ctrl => self.edge(false),
            Code::Char('e') if ctrl => self.edge(true),
            Code::Char('b') if alt => self.word(false),
            Code::Char('f') if alt => self.word(true),
            Code::Home if ctrl => 0,
            Code::End if ctrl => self.all.text.len(),
            Code::Home => self.edge(false),
            Code::End => self.edge(true),
            Code::Left if word => self.word(false),
            Code::Right if word => self.word(true),
            Code::Left => self.step(false),
            Code::Right => self.step(true),
            Code::Up | Code::Down if !word => {
                let near = self.near(room(cx), 1);
                let next = if key.code == Code::Up {
                    near.row.checked_sub(1)
                } else {
                    Some(near.row + 1).filter(|r| *r < near.rows.len())
                };
                let Some(next) = next else {
                    return Typed::Pass;
                };
                let aim = aim.unwrap_or(near.col);
                let to = self.nearest(&near, next, aim);
                self.column = Some(aim);
                to
            }
            _ => match key.letter() {
                Some(c) => return self.type_in(c.encode_utf8(&mut [0; 4])),
                None => return Typed::Pass,
            },
        };
        self.at = to;
        Typed::Moved
    }

    /// Puts the cursor where the person tapped, or opens a folded paste. False when the tap
    /// was on something else. `cell` counts from the start of the row.
    pub fn tap(&mut self, tap: &Tap, cell: u16, cx: &Cx) -> bool {
        let Some((what, n)) = tap.0.split_once(':') else {
            return false;
        };
        let Ok(n) = n.parse::<usize>() else {
            return false;
        };
        match what {
            "row" => {
                let near = self.near(room(cx), cx.rows.into());
                let row = near.rows.iter().rposition(|row| self.begins(row) <= n);
                self.at = self.nearest(&near, row.unwrap_or(0), cell.into());
            }
            "open" => {
                if let Some(fold) = self.all.folds.iter().find(|f| f.start == n).cloned() {
                    let text = self.all.text[fold.clone()].to_owned();
                    self.change(fold, Bit::plain(text), false);
                }
            }
            _ => return false,
        }
        self.column = None;
        true
    }

    /// A tap on a row that `lines_in` drew.
    pub(crate) fn tap_in(&mut self, list: &str, tap: &Tap, cell: u16, cx: &Cx) -> bool {
        let place = tap.0.strip_prefix(list).and_then(|t| t.strip_prefix(' '));
        place.is_some_and(|place| self.tap(&Tap(place.into()), cell, &Cx { rows: 1, ..*cx }))
    }

    /// A copy to draw, with words at the cursor that aren't in the text yet.
    pub(crate) fn with(&self, words: &str) -> Self {
        let mut copy = Self {
            all: self.all.clone(),
            at: self.at,
            one_line: self.one_line,
            ..Self::default()
        };
        if copy.insert(words) {
            copy.soft = self.at..copy.at;
        }
        copy
    }

    /// The rows to draw: at most `cx.rows` of them, around the cursor. An empty field shows
    /// `hint`. `name` is the key of the rows.
    pub fn lines(&self, name: &str, hint: &str, cx: &Cx) -> Vec<Line> {
        let width = room(cx);
        let Near { rows, row, col, .. } = self.near(width, cx.rows.into());
        let show = usize::from(cx.rows).clamp(1, rows.len());
        let top = row.saturating_sub(show / 2).min(rows.len() - show);
        let tone = |soft| if soft { Tone::Dim } else { Tone::Text };
        let line = |r: usize| {
            let mut left = Vec::new();
            let (mut text, mut cells, mut soft) = (String::new(), 0, false);
            for unit in &rows[r] {
                if self.soft.contains(&unit.at) != soft {
                    left.push(Piece::new(tone(soft), mem::take(&mut text)));
                    soft = !soft;
                }
                // Spaces may hang past the edge, where nothing is drawn.
                let fits = unit.cells.min(width.saturating_sub(cells));
                cells += unit.cells;
                match unit.kind {
                    Kind::Letter => text.push_str(&unit.shown),
                    Kind::Space => text.push_str(&" ".repeat(fits)),
                    Kind::Break => {}
                    Kind::Fold => {
                        let open = format!("open:{}", unit.at);
                        left.push(Piece::new(tone(soft), mem::take(&mut text)));
                        left.push(Piece::tap(Tone::Dim, &*unit.shown, open));
                    }
                }
            }
            left.push(if self.is_empty() {
                Piece::new(Tone::Dim, hint)
            } else {
                Piece::new(tone(soft), text)
            });
            let here = cx.focused && r == row;
            Line {
                cursor: here.then_some(col.min(width) as u16),
                marked: here,
                edge: (r == top).then_some(FIELD),
                tap: Some(Tap(format!("row:{}", self.begins(&rows[r])))),
                ..Line::new(name, left)
            }
        };
        (top..top + show).map(line).collect()
    }

    /// The row of a field in a list under the prompt. Its taps begin with the name of the list,
    /// so that the prompt's own field doesn't claim them.
    pub(crate) fn lines_in(&self, list: &str, hint: &str, cx: &Cx) -> Vec<Line> {
        let mut lines = self.lines(list, hint, &Cx { rows: 1, ..*cx });
        for line in &mut lines {
            let words = line.left.iter_mut().filter_map(|piece| match piece {
                Piece::Text { tap, .. } => tap.as_mut(),
                _ => None,
            });
            for tap in line.tap.iter_mut().chain(words) {
                tap.0 = format!("{list} {}", tap.0);
            }
        }
        lines
    }

    /// What to keep when Vapor restarts.
    pub fn save(&self) -> serde_json::Value {
        serde_json::json!({ "text": self.all.text, "folds": self.all.folds, "at": self.at })
    }

    /// Takes back what [`Field::save`] gave. Anything else changes nothing.
    pub fn restore(&mut self, saved: serde_json::Value) {
        let at = saved["at"].as_u64().map_or(usize::MAX, |n| n as usize);
        let Ok(mut all) = serde_json::from_value::<Bit>(saved) else {
            return;
        };
        let mut end = 0;
        let sound = all.folds.iter().all(|f| {
            let after = f.start >= end && f.start < f.end;
            end = f.end;
            after && all.text.get(f.clone()).is_some()
        });
        let clean = self.clean(&all.text);
        if clean.len() > MOST {
            return;
        }
        if !sound || clean != all.text {
            all = Bit::plain(clean);
        }
        *self = Self {
            all,
            one_line: self.one_line,
            ..Self::default()
        };
        self.at = self.settle(at);
    }

    // ---- Changes ----

    /// Line ends become `\n`. Anything that would move the terminal's own cursor is left out.
    fn clean(&self, text: &str) -> String {
        text.replace("\r\n", "\n")
            .chars()
            .filter_map(|c| match c {
                '\r' | '\n' | '\t' if self.one_line => Some(' '),
                '\r' => Some('\n'),
                '\n' | '\t' => Some(c),
                _ => (!c.is_control()).then_some(c),
            })
            .collect()
    }

    fn type_in(&mut self, text: &str) -> Typed {
        if text == "\n" && self.one_line {
            return Typed::Pass;
        }
        let text = self.clean(text);
        if !text.is_empty() && self.change(self.at..self.at, Bit::plain(text), true) {
            Typed::Changed
        } else {
            Typed::Moved
        }
    }

    /// Deletes from the cursor to another place.
    fn delete(&mut self, to: usize, typing: bool) -> Typed {
        let part = self.at.min(to)..self.at.max(to);
        if part.is_empty() {
            return Typed::Moved;
        }
        let typing = typing && !self.folded(part.start);
        self.change(part, Bit::default(), typing);
        Typed::Changed
    }

    fn change(&mut self, part: Range<usize>, new: Bit, typing: bool) -> bool {
        if self.all.text.len() - part.len() + new.text.len() > MOST {
            return false;
        }
        let (start, before) = (part.start, self.at);
        self.changes += 1;
        let old = self.swap(part, &new);
        self.at = self.settle(start + new.text.len());
        self.column = None;
        let step = Step {
            start,
            old,
            new,
            before,
            after: self.at,
            typing,
        };
        self.redo.clear();
        if !self.undo.back_mut().is_some_and(|last| last.join(&step)) {
            self.undo.push_back(step);
        }
        while self.undo.len() > STEPS
            || self.undo.iter().map(Step::bytes).sum::<usize>() > STEP_BYTES
        {
            self.undo.pop_front();
        }
        true
    }

    /// Puts `new` in place of a part, and returns what stood there.
    fn swap(&mut self, part: Range<usize>, new: &Bit) -> Bit {
        let folds = &mut self.all.folds;
        let first = folds.partition_point(|f| f.end <= part.start);
        let last = folds.partition_point(|f| f.start < part.end);
        let mut later = folds.split_off(last);
        let mut gone = folds.split_off(first);
        for fold in &mut gone {
            *fold = fold.start - part.start..fold.end - part.start;
        }
        for fold in &mut later {
            let moved = |at: usize| at - part.len() + new.text.len();
            *fold = moved(fold.start)..moved(fold.end);
        }
        let added = new.folds.iter();
        folds.extend(added.map(|f| f.start + part.start..f.end + part.start));
        folds.extend(later);
        let text = self.all.text[part.clone()].to_owned();
        self.all.text.replace_range(part, &new.text);
        Bit { text, folds: gone }
    }

    fn undo(&mut self) -> Typed {
        let Some(step) = self.undo.pop_back() else {
            return Typed::Moved;
        };
        self.swap(step.start..step.start + step.new.text.len(), &step.old);
        self.at = step.before;
        self.redo.push(step);
        // The next letter begins a step of its own.
        if let Some(last) = self.undo.back_mut() {
            last.typing = false;
        }
        Typed::Changed
    }

    fn redo(&mut self) -> Typed {
        let Some(mut step) = self.redo.pop() else {
            return Typed::Moved;
        };
        self.swap(step.start..step.start + step.old.text.len(), &step.new);
        self.at = step.after;
        step.typing = false;
        self.undo.push_back(step);
        Typed::Changed
    }

    // ---- Places ----

    fn fold_around(&self, at: usize) -> Option<Range<usize>> {
        let inside = |f: &&Range<usize>| f.start < at && at < f.end;
        self.all.folds.iter().find(inside).cloned()
    }

    /// The fold that holds the letter at this place.
    fn fold_with(&self, at: usize) -> Option<&Range<usize>> {
        self.all.folds.iter().find(|f| f.contains(&at))
    }

    /// The text around a place, up to the nearest folds.
    fn stretch(&self, at: usize) -> Range<usize> {
        let folds = &self.all.folds;
        let before = folds.iter().rfind(|f| f.end <= at);
        let after = folds.iter().find(|f| f.start >= at);
        before.map_or(0, |f| f.end)..after.map_or(self.all.text.len(), |f| f.start)
    }

    /// The first place at or after `at` where the cursor may stand.
    fn settle(&self, at: usize) -> usize {
        let text = &self.all.text;
        let mut at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at += 1;
        }
        if let Some(fold) = self.fold_around(at) {
            return fold.end;
        }
        let near = self.stretch(at);
        let part = &text[near.clone()];
        let mut letters = GraphemeCursor::new(at - near.start, part.len(), true);
        if letters.is_boundary(part, 0) != Ok(false) {
            return at;
        }
        let next = letters.next_boundary(part, 0).ok().flatten();
        next.map_or(near.end, |n| near.start + n)
    }

    /// One letter or fold to the left or right.
    fn step(&self, right: bool) -> usize {
        let near = self.stretch(self.at);
        let mut folds = self.all.folds.iter();
        if right {
            if let Some(fold) = folds.find(|f| f.start == self.at) {
                return fold.end;
            }
            let mut letters = self.all.text[self.at..near.end].graphemes(true);
            self.at + letters.next().map_or(0, str::len)
        } else {
            if let Some(fold) = folds.find(|f| f.end == self.at) {
                return fold.start;
            }
            let mut letters = self.all.text[near.start..self.at].graphemes(true);
            self.at - letters.next_back().map_or(0, str::len)
        }
    }

    /// The far end of the next word, run of signs, or fold. Unicode says what a word is, so
    /// this also holds for writing without spaces.
    fn word(&self, right: bool) -> usize {
        let (mut at, mut seen) = (self.at, Chunk::Space);
        while let Some((next, chunk)) = self.chunk(at, right) {
            if seen != Chunk::Space && (seen, chunk) != (Chunk::Signs, Chunk::Signs) {
                break;
            }
            (at, seen) = (next, chunk);
        }
        at
    }

    fn chunk(&self, at: usize, right: bool) -> Option<(usize, Chunk)> {
        let (text, near) = (&self.all.text, self.stretch(at));
        let mut to = at;
        if right {
            if let Some(fold) = self.all.folds.iter().find(|f| f.start == at) {
                return Some((fold.end, Chunk::Fold));
            }
            for part in text[at..near.end].split_word_bounds() {
                to += part.len();
                if self.settle(to) == to {
                    return Some((to, Chunk::of(&text[at..to])));
                }
            }
        } else {
            if let Some(fold) = self.all.folds.iter().find(|f| f.end == at) {
                return Some((fold.start, Chunk::Fold));
            }
            for part in text[near.start..at].split_word_bounds().rev() {
                to -= part.len();
                if self.settle(to) == to {
                    return Some((to, Chunk::of(&text[to..at])));
                }
            }
        }
        None
    }

    /// The start or the end of the cursor's line.
    fn edge(&self, right: bool) -> usize {
        let line = self.line(self.at);
        if right { line.end } else { line.start }
    }

    /// The line around a place, without its line end. Line ends inside a fold don't count.
    fn line(&self, at: usize) -> Range<usize> {
        let text = &self.all.text;
        let (mut start, mut end) = (at, at);
        let start = loop {
            match text[..start].rfind('\n') {
                Some(before) => match self.fold_with(before) {
                    Some(fold) => start = fold.start,
                    None => break before + 1,
                },
                None => break 0,
            }
        };
        let end = loop {
            match text[end..].find('\n') {
                Some(after) => match self.fold_with(end + after) {
                    Some(fold) => end = fold.end,
                    None => break end + after,
                },
                None => break text.len(),
            }
        };
        start..end
    }

    // ---- Rows ----

    /// What stands in a part of the text that cuts no fold and no letter.
    fn units(&self, part: Range<usize>, width: usize) -> impl Iterator<Item = Unit<'_>> {
        let (text, folds) = (&self.all.text, &self.all.folds);
        let first = folds.partition_point(|f| f.start < part.start);
        let last = folds.partition_point(|f| f.start < part.end);
        let folds = &folds[first..last];
        let starts = std::iter::once(part.start).chain(folds.iter().map(|f| f.end));
        let ends = folds.iter().map(Some).chain(std::iter::once(None));
        starts.zip(ends).flat_map(move |(start, fold)| {
            let end = fold.map_or(part.end, |f| f.start);
            let letters = text[start..end].grapheme_indices(true).map(move |(i, s)| {
                let (kind, cells) = match s {
                    "\n" => (Kind::Break, 0),
                    "\t" => (Kind::Space, 4),
                    s if s.chars().all(char::is_whitespace) => (Kind::Space, s.width().max(1)),
                    s => (Kind::Letter, s.width()),
                };
                Unit {
                    at: start + i,
                    shown: s.into(),
                    cells,
                    kind,
                }
            });
            let folded = fold.map(|f| {
                let mut shown = label(&text[f.clone()]);
                shown.truncate(width);
                Unit {
                    at: f.start,
                    cells: shown.len(),
                    shown: shown.into(),
                    kind: Kind::Fold,
                }
            });
            letters.chain(folded)
        })
    }

    /// The part of a line around a place that wraps on its own, with the line end after it. A
    /// short line is one piece. The answer also says whether the text ends with it.
    fn piece(&self, at: usize) -> (Range<usize>, bool) {
        let line = self.line(at);
        let mut start = line.start;
        loop {
            let end = self.cut(start, line.end);
            if end == line.end {
                let last = end == self.all.text.len();
                return (start..end + usize::from(!last), last);
            }
            if at < end {
                return (start..end, false);
            }
            start = end;
        }
    }

    /// Where the piece that begins here ends: after a space, if there is one close by.
    fn cut(&self, start: usize, end: usize) -> usize {
        if end - start <= PIECE {
            return end;
        }
        let from = self.settle(start + PIECE);
        let close = &self.all.text[from..self.stretch(from).end.min(end)];
        let mut letters = close.grapheme_indices(true).take(PIECE / 16);
        let space = letters.find(|(_, s)| s.chars().all(char::is_whitespace));
        space.map_or(from, |(i, s)| from + i + s.len())
    }

    /// The rows around the cursor, with this many or more before its own and after it, as far
    /// as the text goes.
    fn near(&self, width: usize, more: usize) -> Near<'_> {
        let (own, mut ends) = self.piece(self.at);
        let (mut start, mut end) = (own.start, own.end);
        let mut rows = self.wrap(own, ends, width);
        let (mut row, col) = self.place(&rows);
        while row < more && start > 0 {
            let before = self.all.text[..start].char_indices().next_back();
            let (piece, _) = self.piece(before.map_or(0, |(at, _)| at));
            start = piece.start;
            let mut above = self.wrap(piece, false, width);
            row += above.len();
            above.append(&mut rows);
            rows = above;
        }
        while rows.len() - row <= more && !ends {
            let piece;
            (piece, ends) = self.piece(end);
            end = piece.end;
            rows.append(&mut self.wrap(piece, ends, width));
        }
        Near {
            rows,
            row,
            col,
            ends,
        }
    }

    /// Where a row begins. Only the last one can be empty.
    fn begins(&self, row: &[Unit<'_>]) -> usize {
        row.first().map_or(self.all.text.len(), |unit| unit.at)
    }

    /// Breaks a piece after a space, and beside wide letters, which need no spaces. Cuts a word
    /// only when it is longer than a row. At the end of the text the last row may be empty.
    fn wrap(&self, piece: Range<usize>, last: bool, width: usize) -> Vec<Vec<Unit<'_>>> {
        let (mut rows, mut row) = (Vec::new(), Vec::<Unit<'_>>::new());
        // `word` is where the last word on the row begins.
        let (mut cells, mut word) = (0, 0);
        for unit in self.units(piece, width) {
            let apart = unit.kind != Kind::Letter || unit.cells > 1;
            if apart {
                word = row.len();
            }
            let hangs = matches!(unit.kind, Kind::Space | Kind::Break);
            if !hangs && !row.is_empty() && cells + unit.cells > width {
                let rest = row.split_off(if word > 0 { word } else { row.len() });
                rows.push(mem::replace(&mut row, rest));
                cells = row.iter().map(|u| u.cells).sum();
                word = 0;
            }
            cells += unit.cells;
            let ends = unit.kind == Kind::Break;
            row.push(unit);
            if apart {
                word = row.len();
            }
            if ends {
                rows.push(mem::take(&mut row));
                (cells, word) = (0, 0);
            }
        }
        if last || !row.is_empty() {
            rows.push(row);
        }
        rows
    }

    /// The row and the column of the cursor.
    fn place(&self, rows: &[Vec<Unit<'_>>]) -> (usize, usize) {
        let mut cells = 0;
        for (r, row) in rows.iter().enumerate() {
            cells = 0;
            for unit in row {
                if unit.at == self.at {
                    return (r, cells);
                }
                cells += unit.cells;
            }
        }
        (rows.len() - 1, cells)
    }

    /// The place on a row that is nearest to a column, from the left. Only the last row has a
    /// place after its last letter. On any other row, that place is the start of the next.
    fn nearest(&self, near: &Near<'_>, row: usize, column: usize) -> usize {
        let mut cells = 0;
        let mut place = self.all.text.len();
        for unit in &near.rows[row] {
            if cells > column {
                return place;
            }
            place = unit.at;
            cells += unit.cells;
        }
        if near.ends && row + 1 == near.rows.len() && cells <= column {
            self.all.text.len()
        } else {
            place
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const CX: Cx = Cx {
        width: 40,
        rows: 20,
        focused: true,
        now: 0,
        utc_offset: 0,
        pictures: false,
        room: None,
        tall: false,
        tiles: false,
        beside: None,
    };

    fn with(text: &str) -> Field {
        let mut field = Field::default();
        assert!(field.insert(text));
        field
    }

    fn plain(code: Code) -> Key {
        Key::plain(code)
    }

    fn ctrl(c: char) -> Key {
        Key {
            ctrl: true,
            ..plain(Code::Char(c))
        }
    }

    fn alt(code: Code) -> Key {
        Key {
            alt: true,
            ..plain(code)
        }
    }

    fn type_all(field: &mut Field, text: &str) {
        for c in text.chars() {
            field.key(plain(Code::Char(c)), &CX);
        }
    }

    /// The text with `|` where the cursor stands.
    fn shown(field: &Field) -> String {
        let (before, after) = field.text().split_at(field.at());
        format!("{before}|{after}")
    }

    /// The rows on screen, and the row and column of the cursor.
    fn drawn(field: &Field, width: u16, rows: u16) -> (Vec<String>, Option<(usize, u16)>) {
        let lines = field.lines("f", "Hint", &Cx { width, rows, ..CX });
        let cursor = lines.iter().position(|l| l.cursor.is_some());
        let cursor = cursor.map(|row| (row, lines[row].cursor.unwrap()));
        (lines.iter().map(Line::text).collect(), cursor)
    }

    #[test]
    fn words_end_where_a_reader_of_that_language_expects() {
        // Each `|` is where one more press of Alt+Left stops, from the end of the text.
        for text in [
            "|fix |the |upload |test",
            "|don't |stop",
            "|run |src|/|main.rs",
            "|cargo |test |--|all",
            "|größer |als |früher",
            "|Почини |тест",
            "|أصلح |الاختبار",
            "|修|复|上|传",
            "|テスト|を|直|す",
            "|e\u{301}te\u{301} |noe\u{308}l",
            "|ok |👩‍💻 |🇳🇱",
        ] {
            let mut field = with(&text.replace('|', ""));
            let mut stops = Vec::new();
            while field.at() > 0 {
                field.key(alt(Code::Left), &CX);
                stops.push(field.at());
            }
            let mut marked = field.text().to_owned();
            for stop in stops {
                marked.insert(stop, '|');
            }
            assert_eq!(marked, text);
        }
        let mut field = with("fix the test");
        field.key(ctrl('a'), &CX);
        field.key(alt(Code::Right), &CX);
        assert_eq!(shown(&field), "fix| the test");
        field.key(alt(Code::Char('f')), &CX);
        assert_eq!(shown(&field), "fix the| test");
        field.key(alt(Code::Char('b')), &CX);
        assert_eq!(shown(&field), "fix |the test");
    }

    #[test]
    fn a_letter_of_several_code_points_is_one_step() {
        let mut field = with("a👩‍💻e\u{301}");
        field.key(plain(Code::Left), &CX);
        assert_eq!(shown(&field), "a👩‍💻|e\u{301}");
        field.key(plain(Code::Backspace), &CX);
        assert_eq!(shown(&field), "a|e\u{301}");
        field.key(plain(Code::Delete), &CX);
        assert_eq!(field.text(), "a");
    }

    #[test]
    fn the_usual_editing_keys_work() {
        let mut field = with("one two\nthree four");
        field.key(ctrl('w'), &CX);
        assert_eq!(shown(&field), "one two\nthree |");
        field.key(ctrl('a'), &CX);
        assert_eq!(shown(&field), "one two\n|three ");
        field.key(ctrl('k'), &CX);
        assert_eq!(shown(&field), "one two\n|");
        field.key(ctrl('u'), &CX);
        assert_eq!(shown(&field), "one two|");
        field.key(plain(Code::Home), &CX);
        field.key(plain(Code::Right), &CX);
        field.key(alt(Code::Backspace), &CX);
        assert_eq!(shown(&field), "|ne two");
        field.key(ctrl('e'), &CX);
        field.key(alt(Code::Enter), &CX);
        field.key(ctrl('j'), &CX);
        assert_eq!(shown(&field), "ne two\n\n|");
        assert_eq!(field.key(plain(Code::Enter), &CX), Typed::Pass);
        assert_eq!(field.key(plain(Code::Tab), &CX), Typed::Pass);
        assert_eq!(field.key(ctrl('s'), &CX), Typed::Pass);
        assert_eq!(field.key(plain(Code::Left), &CX), Typed::Moved);
        assert_eq!(field.key(plain(Code::Char('x')), &CX), Typed::Changed);
    }

    #[test]
    fn undo_takes_back_a_word_at_a_time_and_redo_brings_it_back() {
        let mut field = Field::default();
        type_all(&mut field, "fix the test");
        for text in ["fix the ", "fix ", ""] {
            assert_eq!(field.key(ctrl('z'), &CX), Typed::Changed);
            assert_eq!(field.text(), text);
        }
        assert_eq!(field.key(ctrl('z'), &CX), Typed::Moved);
        field.key(ctrl('y'), &CX);
        field.key(ctrl('y'), &CX);
        assert_eq!(field.text(), "fix the ");
        for _ in 0..4 {
            field.key(plain(Code::Backspace), &CX);
        }
        assert_eq!(field.text(), "fix ");
        field.key(ctrl('z'), &CX);
        assert_eq!(shown(&field), "fix the |");
    }

    #[test]
    fn a_long_paste_folds_and_the_text_keeps_every_letter() {
        let mut field = with("Read this: ");
        let log = "a line\n".repeat(12);
        assert!(field.paste(&log));
        type_all(&mut field, "Fix it");
        let whole = format!("Read this: {log}Fix it");
        assert_eq!(field.text(), whole);
        let row = "Read this: [paste · 12 lines]Fix it";
        assert_eq!(drawn(&field, 60, 9).0, [row]);

        field.key(ctrl('a'), &CX);
        assert_eq!(field.at(), 0, "line ends inside a fold don't count");
        for _ in 0.."Read this: ".len() + 1 {
            field.key(plain(Code::Right), &CX);
        }
        field.key(plain(Code::Backspace), &CX);
        assert_eq!(field.text(), "Read this: Fix it");
        field.key(ctrl('z'), &CX);
        assert_eq!(drawn(&field, 60, 9).0, [row]);

        assert!(field.tap(&Tap("open:11".into()), 0, &CX));
        assert_eq!(field.text(), whole);
        assert_eq!(drawn(&field, 60, 99).0.len(), 13);

        let mut short = Field::default();
        short.paste("two\r\nlines\x1b[31m");
        assert_eq!(short.text(), "two\nlines[31m");
        assert_eq!(drawn(&short, 60, 9).0.len(), 2);
    }

    #[test]
    fn an_earlier_prompt_shows_its_first_line_and_folds_a_long_rest() {
        let mut field = with("A draft");
        let long = format!("Read this:\n{}Fix it", "a line\n".repeat(12));
        assert!(field.recall(&long));
        assert_eq!(field.text(), long);
        assert_eq!(drawn(&field, 60, 9).0, ["Read this:", "[paste · 13 lines]"]);
        field.recall("Two\nlines");
        assert_eq!(drawn(&field, 60, 9).0, ["Two", "lines"]);
        field.key(ctrl('z'), &CX);
        field.key(ctrl('z'), &CX);
        assert_eq!(field.text(), "A draft");
    }

    #[test]
    fn words_that_come_late_leave_the_cursor_at_its_letter() {
        let mut field = Field::default();
        field.insert("say at a test, then go");
        field.at = "say at a test, th".len();
        assert!(field.mend(4..13, "Add a test"));
        assert_eq!(field.text(), "say Add a test, then go");
        assert_eq!(field.at(), "say Add a test, th".len());
        field.at = 2;
        assert!(field.mend(4..14, "Go"));
        assert_eq!((field.text(), field.at()), ("say Go, then go", 2));

        field.go_back("say at a test", 5);
        assert_eq!((field.text(), field.at()), ("say at a test", 5));
        let undo = Key {
            ctrl: true,
            ..Key::plain(Code::Char('z'))
        };
        field.key(undo, &CX);
        assert_eq!(field.text(), "say Go, then go");
    }

    #[test]
    fn words_that_may_change_are_dim_and_only_in_the_drawing() {
        let mut field = Field::default();
        field.insert("one three");
        field.at = 4;
        let shown = field.with("two ").lines("prompt", "", &CX);
        let pieces: Vec<_> = (shown[0].left.iter())
            .filter_map(|piece| match piece {
                Piece::Text { text, tone, .. } if !text.is_empty() => Some((&**text, *tone)),
                _ => None,
            })
            .collect();
        let all = [
            ("one ", Tone::Text),
            ("two ", Tone::Dim),
            ("three", Tone::Text),
        ];
        assert_eq!(pieces, all);
        assert_eq!(shown[0].cursor, Some(8));
        assert_eq!(field.text(), "one three");
    }

    #[test]
    fn rows_break_between_words_and_the_cursor_follows() {
        let field = with("fix the flaky upload test ");
        let (rows, cursor) = drawn(&field, 11, 9);
        assert_eq!(rows, ["fix the ", "flaky ", "upload ", "test "]);
        assert_eq!(cursor, Some((3, 5)));
        let (rows, cursor) = drawn(&field, 11, 2);
        assert_eq!(rows, ["upload ", "test "]);
        assert_eq!(cursor, Some((1, 5)));
        // A word that is too long is cut. A space at the edge isn't drawn.
        assert_eq!(
            drawn(&with("abcdefghijkl mn"), 7, 9).0,
            ["abcdef", "ghijkl", "mn"]
        );
        assert_eq!(drawn(&with("修复上传测试"), 8, 9).0, ["修复上", "传测试"]);
    }

    #[test]
    fn up_and_down_keep_the_column_and_pass_at_the_edges() {
        let mut field = with("a long line\nab\nanother one");
        assert_eq!(field.key(plain(Code::Up), &CX), Typed::Moved);
        assert_eq!(shown(&field), "a long line\nab|\nanother one");
        field.key(plain(Code::Up), &CX);
        assert_eq!(shown(&field), "a long line|\nab\nanother one");
        assert_eq!(field.key(plain(Code::Up), &CX), Typed::Pass);
        field.key(plain(Code::Down), &CX);
        field.key(plain(Code::Down), &CX);
        assert_eq!(shown(&field), "a long line\nab\nanother one|");
        assert_eq!(field.key(plain(Code::Down), &CX), Typed::Pass);
    }

    /// Each row of the text, and the row of the cursor.
    fn all_rows(field: &Field, width: usize) -> (Vec<Range<usize>>, usize) {
        let near = field.near(width, usize::MAX);
        let mut starts: Vec<_> = near.rows.iter().map(|row| field.begins(row)).collect();
        assert!(near.ends && starts[0] == 0);
        starts.push(field.text().len());
        (starts.windows(2).map(|w| w[0]..w[1]).collect(), near.row)
    }

    #[test]
    fn a_very_long_line_wraps_only_near_the_cursor() {
        let mut field = with(&"Put the retry behind the lock. ".repeat(1_000));
        let (rows, last) = all_rows(&field, 39);
        assert_eq!(last, rows.len() - 1);
        for row in &rows {
            let text = &field.text()[row.clone()];
            assert!(
                text.trim_end().width() <= 39 && text.ends_with(' '),
                "{text:?}"
            );
        }
        // Up and Down go through all of them, and each is next to the one before.
        for row in rows.iter().rev().skip(1) {
            assert_eq!(field.key(plain(Code::Up), &CX), Typed::Moved);
            assert!(row.contains(&field.at()));
        }
        assert_eq!(field.key(plain(Code::Up), &CX), Typed::Pass);
        for row in &rows[1..] {
            assert_eq!(field.key(plain(Code::Down), &CX), Typed::Moved);
            assert!(row.contains(&field.at()) || row.end == field.at());
        }
        let near = field.near(39, 4);
        assert!(near.rows.iter().map(Vec::len).sum::<usize>() < 3 * PIECE);
        // A line without a space is cut too, and no letter of several code points is.
        for letters in ["x", "猫", "👩‍💻", "🇳🇴"] {
            let field = with(&letters.repeat(9_000));
            let (rows, _) = all_rows(&field, 39);
            assert!(rows.iter().all(|row| field.settle(row.start) == row.start));
            assert!(
                rows.iter()
                    .all(|row| field.text()[row.clone()].width() <= 39)
            );
        }
    }

    #[test]
    fn a_tap_puts_the_cursor_under_the_finger() {
        let mut field = with("fix the 修复 test\nnow");
        for (row, cell, text) in [
            (0, 4, "fix |the 修复 test\nnow"),
            (0, 9, "fix the |修复 test\nnow"),
            (0, 99, "fix the 修复 test|\nnow"),
            (1, 1, "fix the 修复 test\nn|ow"),
            (1, 99, "fix the 修复 test\nnow|"),
        ] {
            let tap = field.lines("f", "", &CX)[row].tap.clone().unwrap();
            assert!(field.tap(&tap, cell, &CX));
            assert_eq!(shown(&field), text);
        }
        assert!(!field.tap(&Tap("model:opus".into()), 0, &CX));
    }

    #[test]
    fn setting_the_text_changes_only_what_differs() {
        let mut field = with("Read ");
        field.paste(&"x".repeat(1_000));
        field.insert(" and fix it");
        let new = format!("Read {} and explain it", "x".repeat(1_000));
        field.set(&new);
        assert_eq!(field.text(), new);
        let row = "Read [paste · 1000 letters] and explain it";
        assert_eq!(drawn(&field, 60, 9).0, [row]);
        assert_eq!(field.take(), new);
        assert_eq!(drawn(&field, 60, 9), (vec!["Hint".into()], Some((0, 0))));
        field.key(ctrl('z'), &CX);
        assert_eq!(
            drawn(&field, 60, 9).0,
            [row],
            "undo brings back what was taken"
        );
    }

    #[test]
    fn a_restart_keeps_the_text_the_folds_and_the_cursor() {
        let mut field = with("See ");
        field.paste(&"y\n".repeat(30));
        field.key(plain(Code::Left), &CX);
        let mut next = Field::default();
        next.restore(field.save());
        assert_eq!(shown(&next), shown(&field));
        assert_eq!(drawn(&next, 40, 9), drawn(&field, 40, 9));
        // A damaged file must not stop Vapor from starting.
        for saved in [
            serde_json::json!(null),
            serde_json::json!({"text": 3}),
            serde_json::json!({"text": "é", "folds": [{"start": 1, "end": 9}], "at": 1}),
            serde_json::json!({"text": "ab", "folds": [{"start": 1, "end": 2}, {"start": 0, "end": 1}]}),
        ] {
            next.restore(saved);
            next.key(plain(Code::Left), &CX);
            next.lines("f", "", &CX);
        }
        assert_eq!(next.text(), "ab");
    }

    #[test]
    fn a_search_field_stays_on_one_line() {
        let mut field = Field::one_line();
        field.paste("two\nlines");
        assert_eq!(field.text(), "two lines");
        assert_eq!(field.key(ctrl('j'), &CX), Typed::Pass);
        assert_eq!(field.key(plain(Code::Up), &CX), Typed::Pass);
    }

    #[test]
    fn nothing_changes_when_the_text_would_be_too_long() {
        let mut field = Field::default();
        assert!(field.paste(&"x".repeat(MOST)));
        assert!(!field.insert("y"));
        assert!(!field.paste("y"));
        assert_eq!(field.key(plain(Code::Char('y')), &CX), Typed::Moved);
        assert_eq!(field.text().len(), MOST);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(96))]

        #[test]
        fn any_keys_keep_the_cursor_between_letters_and_undo_is_exact(
            actions in prop::collection::vec((0u8..21, 0usize..7), 1..60),
            width in 12u16..40,
        ) {
            const LETTERS: [&str; 7] = ["e", "\u{301}", "猫", "👩‍💻", "\n", " ", "🇳"];
            let cx = Cx { width, rows: 5, ..CX };
            let mut field = Field::default();
            // The text before each step that undo knows.
            let mut before = Vec::new();
            for (action, n) in actions {
                // Terminals send a letter of several code points one point at a time.
                let typed = if action <= 5 { LETTERS[n] } else { "-" };
                for c in typed.chars() {
                    let (text, known) = (field.text().to_owned(), field.undo.len());
                    match action {
                        0..=5 => { field.key(plain(Code::Char(c)), &cx); }
                        6 => { field.paste("a word, and\tmore\r\n"); }
                        7 => { field.paste(&LETTERS[n].repeat(1_000)); }
                        8 => { field.set(&LETTERS[n].repeat(3)); }
                        9 => {
                            let fold = field.all.folds.first().map_or(0, |f| f.start);
                            field.tap(&Tap(format!("open:{fold}")), 0, &cx);
                        }
                        10 => { field.key(ctrl('z'), &cx); }
                        11 => { field.key(ctrl('y'), &cx); }
                        12 => { field.key(plain(Code::Backspace), &cx); }
                        13 => { field.key(plain(Code::Delete), &cx); }
                        14 => { field.key(ctrl('w'), &cx); }
                        15 => { field.key(ctrl('u'), &cx); }
                        16 => { field.key(alt(Code::Left), &cx); }
                        17 => { field.key(alt(Code::Right), &cx); }
                        18 => { field.key(plain(Code::Left), &cx); }
                        19 => { field.key(plain(Code::Up), &cx); }
                        _ => { field.key(plain(Code::Down), &cx); }
                    }
                    if field.undo.len() > known {
                        before.push(text);
                    } else if field.undo.len() < known {
                        let earlier = before.pop();
                        prop_assert_eq!(Some(field.text()), earlier.as_deref());
                    }
                    prop_assert_eq!(field.settle(field.at()), field.at());
                }
                // What is near the cursor are rows of the whole.
                let (rows, row) = all_rows(&field, 9);
                let near = field.near(9, 2);
                let from = row - near.row;
                prop_assert!(near.row >= 2.min(row));
                prop_assert!(near.ends == (from + near.rows.len() == rows.len()));
                prop_assert!(near.ends || near.rows.len() - near.row > 2);
                for (seen, row) in near.rows.iter().zip(&rows[from..]) {
                    prop_assert_eq!(field.begins(seen), row.start);
                }
                let lines = field.lines("f", "", &cx);
                prop_assert!(lines.len() <= 5);
                prop_assert_eq!(lines.iter().filter(|l| l.cursor.is_some()).count(), 1);
                for line in &lines {
                    let cells: usize = line.left.iter().map(Piece::width).sum();
                    prop_assert!(cells < usize::from(width));
                    prop_assert!(line.cursor.is_none_or(|c| c < width));
                }
            }
            let end = field.text().to_owned();
            let mut steps = 0;
            while field.key(ctrl('z'), &cx) == Typed::Changed {
                steps += 1;
            }
            prop_assert_eq!(field.text(), "");
            for _ in 0..steps {
                field.key(ctrl('y'), &cx);
            }
            prop_assert_eq!(field.text(), end);
        }
    }
}
