// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The text cursor, the selection, words, cuts, and undo, for every field that takes text.
//!
//! Offer a key to [`Field::key`] first. It says whether the field used the key. Draw
//! [`Field::lines`], and give a tap on them to [`Field::tap`] from `Part::tap_at`. Give the field
//! out in `Part::field`. The loop does the rest there: it drags, copies, and moves what one field
//! cut into another.
//!
//! A long paste shows as a short label, while the text keeps every letter of it. The cursor
//! stands only where a person would put it: never inside a letter made of several code
//! points, and never inside a folded paste.

use crate::select::{Grain, span, word_at};
use crate::view::{Code, Cx, FIELD, Join, Key, Line, Piece, Tap, Tone, letters};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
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
    /// Where the selection began. It ends at the cursor.
    from: Option<usize>,
    held: Option<Held>,
    view: View,
    one_line: bool,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    last: Last,
    /// What Ctrl+Y puts back.
    cut: Cut,
    /// What Vapor put on the clipboard last. It may come back from there as a paste.
    clip: Cut,
    /// Set by a cut until somebody asks. True sends that to the clipboard, too.
    fresh: Option<bool>,
    /// The column that Up and Down aim for.
    column: Option<usize>,
    /// Words that may still change, which are dim. Only a copy from [`Field::with`] has any.
    soft: Range<usize>,
    /// How often the text has changed, so that others can tell whether it did.
    changes: u64,
}

/// The rows that the person saw when they last did something in the field.
#[derive(Debug, Clone, Copy, Default)]
struct View {
    width: usize,
    rows: usize,
    /// The first letter on the top row.
    top: usize,
}

/// What the pointer took with its press. A drag goes on from there until the button goes up.
#[derive(Debug, Clone)]
struct Held {
    part: Range<usize>,
    grain: Grain,
    /// The press was on the label of a folded paste. Without a drag, that was a click on it.
    opens: bool,
}

/// The last key, as far as the next one depends on it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Last {
    #[default]
    Other,
    /// Ctrl+A, which takes everything when it comes again.
    LineStart,
    /// Cuts in a row add up. True when one of them went to the clipboard.
    Cut(bool),
}

/// How far a key moves the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Go {
    Letter,
    Word,
    Row,
    /// The edge of the line.
    Edge,
    /// The edge of the text.
    End,
}

/// The rows of a field that the pointer reached while it dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The row that begins with this letter.
    Row(usize),
    Above,
    Below,
}

/// What was cut or copied last, with its folded pastes. All fields share one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cut {
    bit: Bit,
    /// The closed sessions that words outside of it still came from. Of those it has only a piece.
    rest: Vec<String>,
}

impl Cut {
    pub(crate) fn plain(text: impl Into<String>) -> Self {
        Self {
            bit: Bit::plain(text),
            ..Self::default()
        }
    }

    /// Words that were copied from somewhere else on the screen. A long quote is a label.
    pub(crate) fn quote(text: String) -> Self {
        Self {
            bit: Bit::folded(text),
            ..Self::default()
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.bit.text
    }
}

/// A mark on a part of the text. It goes wherever the letters go, and letters that somebody writes
/// beside them or in their place have none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    /// The closed session that the letters came from, or the name that is only text here. 0.8.23
    /// saves the first ones under this key and has to read them again.
    #[serde(rename = "session")]
    of: String,
    part: Range<usize>,
}

/// Puts a mark behind the others. Two that touch are one if they say the same, so equal texts
/// have equal marks.
fn mark(all: &mut Vec<Mark>, next: Mark) {
    match all.last_mut() {
        _ if next.part.is_empty() => {}
        Some(last) if last.part.end == next.part.start && last.of == next.of => {
            last.part.end = next.part.end;
        }
        _ => all.push(next),
    }
}

/// The marks on a part, as they stand in a text where that part begins at `to`.
fn marks(all: &[Mark], part: Range<usize>, to: usize) -> impl Iterator<Item = Mark> {
    all.iter().filter_map(move |mark| {
        let own = mark.part.start.max(part.start)..mark.part.end.min(part.end);
        (!own.is_empty()).then(|| Mark {
            of: mark.of.clone(),
            part: own.start - part.start + to..own.end - part.start + to,
        })
    })
}

/// Puts `new`, the marks on that many letters, in place of those on a part, and returns these.
fn swap_marks(all: &mut Vec<Mark>, part: &Range<usize>, new: &[Mark], letters: usize) -> Vec<Mark> {
    let old = mem::take(all);
    marks(&old, 0..part.start, 0)
        .chain(marks(new, 0..letters, part.start))
        .chain(marks(&old, part.end..usize::MAX, part.start + letters))
        .for_each(|next| mark(all, next));
    marks(&old, part.clone(), 0).collect()
}

/// Text, the parts of it that show as a label, those that came from a closed session, and the
/// names in it that are only text. Whoever cuts, copies, or saves the text takes the rest along.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Bit {
    text: String,
    folds: Vec<Range<usize>>,
    of: Vec<Mark>,
    kept: Vec<Mark>,
}

impl Bit {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Text that came in one piece. A long one is a label.
    fn folded(text: String) -> Self {
        let long = text.len() >= FOLD_LETTERS && text.chars().count() >= FOLD_LETTERS;
        let mut folds = Vec::new();
        if long || text.lines().count() >= FOLD_LINES {
            folds.push(0..text.len());
        }
        Self {
            text,
            folds,
            ..Self::default()
        }
    }

    /// Puts another one after it.
    fn add(&mut self, next: Self) {
        let by = self.text.len();
        let moved = next.folds.into_iter().map(|f| f.start + by..f.end + by);
        self.folds.extend(moved);
        self.text.push_str(&next.text);
        let len = next.text.len();
        marks(&next.of, 0..len, by).for_each(|of| mark(&mut self.of, of));
        marks(&next.kept, 0..len, by).for_each(|name| mark(&mut self.kept, name));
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
        use vapor_core::presentation::{Group, group};
        let facts = [
            self.typing && next.typing && self.after == next.before,
            self.old.text.is_empty(),
            next.new.text.is_empty(),
            self.new
                .text
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace),
            next.new
                .text
                .chars()
                .next()
                .is_some_and(char::is_whitespace),
        ];
        match group(
            facts,
            self.start,
            self.new.text.len(),
            next.start,
            next.old.text.len(),
        ) {
            Group::Insert => self.new.text.push_str(&next.new.text),
            Group::Delete => {
                let mut old = next.old.clone();
                old.add(mem::take(&mut self.old));
                (self.start, self.old) = (next.start, old);
            }
            Group::Separate => return false,
        }
        self.after = next.after;
        true
    }

    fn bytes(&self) -> usize {
        // A name can be longer than the letters that it marks.
        let all = [&self.old, &self.new].into_iter();
        all.map(|bit| bit.text.len() + bit.kept.iter().map(|name| name.of.len()).sum::<usize>())
            .sum()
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

fn is_blank(text: &str) -> bool {
    text.trim_start().is_empty()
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

    #[cfg(feature = "desktop")]
    pub(crate) fn anchor(&self) -> usize {
        self.from.unwrap_or(self.at)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn desktop_select(&mut self, anchor: usize, caret: usize) -> bool {
        if anchor.max(caret) > self.text().len()
            || !self.text().is_char_boundary(anchor)
            || !self.text().is_char_boundary(caret)
        {
            return false;
        }
        // A desktop shows all pasted lines. A caret inside a folded paste
        // opens that fold for the next trip back to the terminal, too.
        let inside = |r: &Range<usize>| {
            (r.start < anchor && anchor < r.end) || (r.start < caret && caret < r.end)
        };
        let boundary = |at| {
            let mut cursor = GraphemeCursor::new(at, self.text().len(), true);
            cursor.is_boundary(self.text(), 0) == Ok(true)
        };
        if !boundary(anchor) || !boundary(caret) {
            return false;
        }
        self.all.folds.retain(|r| !inside(r));
        self.let_go();
        self.from = (anchor != caret).then_some(anchor);
        self.at = caret;
        self.column = None;
        true
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn desktop_replace(
        &mut self,
        anchor: usize,
        caret: usize,
        insert: &str,
        typing: bool,
    ) -> bool {
        let insert = self.clean(insert);
        let Some(doc) =
            vapor_core::presentation::replace(self.text(), anchor, caret, &insert, MOST)
        else {
            return false;
        };
        let start = anchor.min(caret);
        let end = anchor.max(caret);
        // Preserve marks, folds outside the splice and one canonical undo history.
        if !self.text().is_char_boundary(start) || !self.text().is_char_boundary(end) {
            return false;
        }
        let Some(replacement) = doc.get(start..start + insert.len()) else {
            return false;
        };
        if !doc.starts_with(&self.text()[..start])
            || !doc.ends_with(&self.text()[end..])
            || !self.desktop_select(anchor, caret)
        {
            return false;
        }
        let mut bit = Bit::plain(replacement.to_owned());
        if !typing && self.comes_back(replacement) {
            (bit.of, bit.kept) = (self.brought(&self.clip), self.clip.bit.kept.clone());
        }
        self.change(start..end, bit, typing && anchor == caret)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn desktop_history(&mut self, redo: bool) -> bool {
        if redo {
            self.redo();
        } else {
            self.undo();
        }
        true
    }

    /// The closed session whose limits the request here has: the first one that a word of it came
    /// from.
    pub(crate) fn session(&self) -> Option<&str> {
        self.sessions(0..self.all.text.len()).next()
    }

    /// The closed sessions that the words of a part came from.
    fn sessions(&self, part: Range<usize>) -> impl Iterator<Item = &str> {
        let has_words = move |mark: &&Mark| {
            let own = mark.part.start.max(part.start)..mark.part.end.min(part.end);
            self.all.text.get(own).is_some_and(|text| !is_blank(text))
        };
        self.all.of.iter().filter(has_words).map(|mark| &*mark.of)
    }

    /// All of the text came from this session, unless the field knows which words did.
    pub(crate) fn belongs_to(&mut self, session: Option<String>) {
        if let Some(session) = session.filter(|session| self.session() != Some(session)) {
            let part = 0..self.all.text.len();
            self.all.of.clear();
            mark(&mut self.all.of, Mark { of: session, part });
        }
    }

    /// [prompt.names] Esc made this word text, for as long as it belongs to this name.
    pub(crate) fn keep(&mut self, word: Range<usize>, name: String) {
        let letters = word.len();
        let part = 0..letters;
        swap_marks(
            &mut self.all.kept,
            &word,
            &[Mark { of: name, part }],
            letters,
        );
    }

    /// The words that Esc made text, each with its name.
    pub(crate) fn kept(&self) -> impl Iterator<Item = (&Range<usize>, &str)> {
        self.all.kept.iter().map(|mark| (&mark.part, &*mark.of))
    }

    /// Every name counts again.
    pub(crate) fn keep_none(&mut self) {
        self.all.kept.clear();
    }

    /// Puts the cursor after the last letter.
    pub fn move_to_end(&mut self) {
        self.let_go();
        self.at = self.all.text.len();
        self.column = None;
    }

    /// What is selected, if anything is.
    fn selection(&self) -> Option<Range<usize>> {
        let from = self.from.filter(|from| *from != self.at)?;
        Some(from.min(self.at)..from.max(self.at))
    }

    /// What the next letter takes the place of: the selection, or nothing at the cursor.
    fn here(&self) -> Range<usize> {
        self.selection().unwrap_or(self.at..self.at)
    }

    /// The text before and after the place of the next letter.
    pub(crate) fn sides(&self) -> (&str, &str) {
        let (here, text) = (self.here(), &self.all.text);
        (&text[..here.start], &text[here.end..])
    }

    /// The selected letters.
    pub fn selected(&self) -> Option<&str> {
        Some(&self.all.text[self.selection()?])
    }

    /// Selects everything. False when there is nothing.
    pub(crate) fn select_all(&mut self) -> bool {
        self.let_go();
        (self.from, self.at) = (Some(0), self.all.text.len());
        self.selection().is_some()
    }

    /// Drops the selection and leaves the text. False when nothing was selected.
    pub(crate) fn let_go(&mut self) -> bool {
        let had = self.selection().is_some();
        (self.from, self.held, self.last) = (None, None, Last::Other);
        had
    }

    /// A copy of what is selected.
    pub(crate) fn copy(&self) -> Option<Cut> {
        let part = self.selection()?;
        let around = [0..part.start, part.end..self.all.text.len()];
        let rest = around.into_iter().flat_map(|part| self.sessions(part));
        Some(Cut {
            rest: rest.map(str::to_owned).collect(),
            bit: self.part(part),
        })
    }

    /// The same text with the cursor at the same letter, but without the steps to undo.
    pub(crate) fn light(&self) -> Self {
        Self {
            all: self.all.clone(),
            at: self.at,
            ..Self::default()
        }
    }

    /// A copy of everything, for [`Field::go_back`].
    pub(crate) fn whole(&self) -> Cut {
        Cut {
            bit: self.all.clone(),
            ..Cut::default()
        }
    }

    /// What was cut since the last look, and what of it goes to the clipboard.
    pub(crate) fn take_cut(&mut self) -> Option<(Cut, Option<Cut>)> {
        let clipboard = self.fresh.take()?;
        Some((self.cut.clone(), clipboard.then(|| self.clip.clone())))
    }

    /// Gives the field what another one cut, for Ctrl+Y, and what went to the clipboard.
    pub(crate) fn lend(&mut self, cut: &Cut, clip: &Cut) {
        (self.cut, self.clip) = (cut.clone(), clip.clone());
    }

    /// Whether a paste is what was cut or copied here, with marks that go along: a closed request,
    /// a part of one that goes back among its other words, or somebody's own words with a name that
    /// is only text. Then it is the same as with Ctrl+Y.
    pub(crate) fn comes_back(&self, text: &str) -> bool {
        let bit = &self.clip.bit;
        let own = |name: &Mark| marks(&bit.of, name.part.clone(), 0).next().is_none();
        let marked = || bit.kept.iter().any(own) || !self.brought(&self.clip).is_empty();
        self.clean(text) == bit.text && marked()
    }

    /// Ctrl+A was the last key, and there is more than the line that it went to the start of.
    pub(crate) fn offers_all(&self) -> bool {
        self.last == Last::LineStart && self.line(self.at) != (0..self.all.text.len())
    }

    /// Whether Ctrl+Y brings back an undone change instead of a cut.
    #[cfg(test)]
    pub(crate) fn redoes(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Whether Ctrl+Y puts back words of a closed request without their mark.
    #[cfg(test)]
    pub(crate) fn unmarks(&self) -> bool {
        self.redo.is_empty() && self.brought(&self.cut).len() < self.cut.bit.of.len()
    }

    /// Another number after each change that isn't an undo.
    pub(crate) fn changes(&self) -> u64 {
        self.changes
    }

    /// Puts text at the cursor or in the place of the selection. False, and no change, when it
    /// doesn't fit.
    pub fn insert(&mut self, text: &str) -> bool {
        let text = self.clean(text);
        text.is_empty() || self.change(self.here(), Bit::plain(text), false)
    }

    /// The same with pasted text, which is folded when it is long.
    pub fn paste(&mut self, text: &str) -> bool {
        self.paste_rest(text, self.comes_back(text))
    }

    /// The same with what somebody left of a paste. `back` is what [`Field::comes_back`] says about
    /// all of it.
    pub(crate) fn paste_rest(&mut self, rest: &str, back: bool) -> bool {
        let text = self.clean(rest);
        let mut bit = if self.one_line {
            Bit::plain(text)
        } else {
            Bit::folded(text)
        };
        if back {
            (bit.of, bit.kept) = (self.brought(&self.clip), self.clip.bit.kept.clone());
        }
        bit.text.is_empty() || self.change(self.here(), bit, false)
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
        let bit = Bit {
            text,
            folds,
            ..Bit::default()
        };
        self.change(0..self.all.text.len(), bit, false)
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
        self.rework(start..end, &new[start..new_end])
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
        self.rework(part, text)
    }

    /// Puts other words in place of a part while the person goes on. The cursor stays at its
    /// letter, and so does a drag.
    pub(crate) fn mend(&mut self, part: Range<usize>, new: Cut) -> bool {
        let (at, from, held) = (self.at, self.from, self.held.clone());
        let len = new.text().len();
        if !self.change(part.clone(), new.bit, false) {
            return false;
        }
        let moved = |at: usize| match at {
            at if at <= part.start => Some(at),
            at if at >= part.end => Some(at - part.len() + len),
            _ => None,
        };
        if let Some(at) = moved(at) {
            (self.at, self.from) = (at, from.and_then(moved));
        }
        self.held = held.and_then(|held| {
            let part = moved(held.part.start)?..moved(held.part.end)?;
            Some(Held { part, ..held })
        });
        true
    }

    /// Puts what [`Field::whole`] gave in place of everything, with the cursor where it was then.
    pub(crate) fn go_back(&mut self, to: Cut, at: usize) {
        if to.bit != self.all && self.change(0..self.all.text.len(), to.bit, false) {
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
        self.hold(room(cx), cx.rows.into());
        let with_ctrl = |c| Key {
            code: Code::Char(c),
            ctrl: true,
            ..key
        };
        let key = match key.code {
            Code::Undo => with_ctrl('z'),
            Code::Erase => with_ctrl('u'),
            _ => key,
        };
        let (ctrl, alt, shift) = (key.ctrl, key.alt, key.shift);
        let word = ctrl || alt;
        let last = mem::take(&mut self.last);
        self.held = None;
        match key.code {
            Code::Char('j') if ctrl => return self.type_in("\n"),
            Code::Enter if shift || alt => return self.type_in("\n"),
            Code::Char('y') if ctrl && self.redo.is_empty() => return self.put_back(),
            Code::Char('y') if ctrl => return self.redo(),
            Code::Char('z' | 'Z') if ctrl && shift => return self.redo(),
            Code::Char('z') if ctrl => return self.undo(),

            Code::Cut => return self.cut_selection(),
            Code::Char('x') if ctrl => return self.cut_selection(),
            Code::Backspace if word => return self.cut_to(self.word(false), false, last),
            Code::Char('w') if ctrl => return self.cut_to(self.word(false), false, last),
            Code::Delete if word => return self.cut_to(self.word(true), false, last),
            Code::Char('d') if alt => return self.cut_to(self.word(true), false, last),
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
                // Ctrl+U makes room for something else, which may be what was copied elsewhere.
                return self.cut_to(to, right, last);
            }
            // Ctrl+Backspace arrives as Ctrl+H from a terminal without the newer key codes.
            Code::Char('h') if ctrl => return self.delete(self.step(false)),
            Code::Backspace => return self.delete(self.step(false)),
            Code::Char('d') if ctrl => return self.delete(self.step(true)),
            Code::Delete => return self.delete(self.step(true)),

            Code::All if self.is_empty() => return Typed::Pass,
            Code::All => {
                self.select_all();
                return Typed::Moved;
            }
            Code::Char('a') if ctrl && !shift => {
                if last == Last::LineStart {
                    self.select_all();
                    return Typed::Moved;
                }
                self.last = Last::LineStart;
            }
            _ => {}
        }
        let (go, right) = match key.code {
            Code::Char('a') if ctrl => (Go::Edge, false),
            Code::Char('e') if ctrl => (Go::Edge, true),
            Code::Char('b') if alt => (Go::Word, false),
            Code::Char('f') if alt => (Go::Word, true),
            Code::Home if ctrl => (Go::End, false),
            Code::End if ctrl => (Go::End, true),
            Code::Home => (Go::Edge, false),
            Code::End => (Go::Edge, true),
            Code::Left if word => (Go::Word, false),
            Code::Right if word => (Go::Word, true),
            Code::Left => (Go::Letter, false),
            Code::Right => (Go::Letter, true),
            Code::Up if !word => (Go::Row, false),
            Code::Down if !word => (Go::Row, true),
            _ => {
                return match key.letter() {
                    Some(c) => self.type_in(c.encode_utf8(&mut [0; 4])),
                    None => Typed::Pass,
                };
            }
        };
        self.go(go, right, shift)
    }

    /// Moves the cursor. With Shift, the selection follows it. Without, a selection ends, and the
    /// cursor goes on from the side of it that the key points to.
    fn go(&mut self, go: Go, right: bool, shift: bool) -> Typed {
        let aim = self.column.take();
        let end = if right { self.all.text.len() } else { 0 };
        let held = self.selection();
        if shift {
            self.from.get_or_insert(self.at);
        } else {
            self.from = None;
            if let Some(held) = &held {
                self.at = if right { held.end } else { held.start };
            }
        }
        let drops = held.is_some() && !shift;
        let to = match go {
            Go::Letter if drops => self.at,
            Go::Letter => self.step(right),
            Go::Word => self.word(right),
            Go::Edge => self.edge(right),
            Go::End => end,
            Go::Row => {
                let near = self.near(self.view.width, 1);
                let next = if right {
                    Some(near.row + 1).filter(|row| *row < near.rows.len())
                } else {
                    near.row.checked_sub(1)
                };
                match next {
                    Some(next) => {
                        let aim = aim.unwrap_or(near.col);
                        let to = self.nearest(&near, next, aim);
                        self.column = Some(aim);
                        to
                    }
                    None if shift => end,
                    None if drops => self.at,
                    None => return Typed::Pass,
                }
            }
        };
        self.at = to;
        Typed::Moved
    }

    // ---- The pointer ----

    /// Puts the cursor where the person pressed. The loop goes on with [`Field::drag`] and
    /// [`Field::release`], and a click on a folded paste opens it then. False when the press was
    /// on something else. `cell` counts from the start of the row.
    pub fn tap(&mut self, tap: &Tap, cell: u16, cx: &Cx) -> bool {
        let Some((what, n)) = tap.0.split_once(':') else {
            return false;
        };
        let Ok(n) = n.parse::<usize>() else {
            return false;
        };
        let opens = match what {
            "row" => false,
            "open" => true,
            _ => return false,
        };
        self.hold(room(cx), cx.rows.into());
        self.let_go();
        self.column = None;
        if !opens {
            self.at = self.under(Reach::Row(n), cell);
        } else if self.all.folds.iter().any(|fold| fold.start == n) {
            self.at = n;
        } else {
            return true;
        }
        self.grab(Grain::Letter);
        if let Some(held) = &mut self.held {
            held.opens = opens;
        }
        true
    }

    /// The first letter of the row that a tap is on, if it is a row of a field. A part with more
    /// than one field may put a word of its own before or after it.
    pub(crate) fn row_of(tap: &Tap) -> Option<usize> {
        let row = |word: &str| word.strip_prefix("row:")?.parse().ok();
        tap.0.split(' ').take(2).find_map(row)
    }

    /// A press on empty space beside the text puts the cursor after the last letter. `cx` is the
    /// one that the field is drawn with.
    pub(crate) fn tap_beside(&mut self, cx: &Cx) {
        self.hold(room(cx), cx.rows.into());
        self.move_to_end();
        self.grab(Grain::Letter);
    }

    /// Begins to drag at the cursor, which a press has just put there. After more than one click
    /// it takes the word or the line at once.
    pub(crate) fn grab(&mut self, grain: Grain) {
        let part = self.taken(self.at, grain);
        if grain != Grain::Letter {
            (self.from, self.at) = (Some(part.start), part.end);
        }
        self.held = Some(Held {
            part,
            grain,
            opens: false,
        });
    }

    /// Whether the pointer holds the text, so that a drag selects.
    pub(crate) fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// The button went up. True when that opened a folded paste, which only a click does.
    pub(crate) fn release(&mut self, click: bool) -> bool {
        let Some(held) = self.held.take().filter(|held| held.opens && click) else {
            return false;
        };
        let mut bit = self.part(held.part.clone());
        bit.folds.clear();
        self.change(held.part, bit, false)
    }

    /// The pointer came here with its button down. The selection holds what lies under both of
    /// its ends. False when that is what it held before, or when nothing holds the text any more.
    pub(crate) fn drag(&mut self, to: Reach, cell: u16) -> bool {
        let Some(held) = &mut self.held else {
            return false;
        };
        held.opens = false;
        let Held { part, grain, .. } = held.clone();
        self.hold(self.view.width, self.view.rows);
        let here = self.taken(self.under(to, cell), grain);
        let (from, at) = span(&part, &here);
        let was = (self.from, self.at);
        (self.from, self.at, self.column) = (Some(from), at, None);
        was != (self.from, self.at)
    }

    /// The place at a cell of a row in view, or of the next row outside of it.
    fn under(&self, to: Reach, cell: u16) -> usize {
        // A list can show a row several blank lines away from the editing cursor.
        let at = match to {
            Reach::Row(start) => self.settle_back(start),
            _ => self.at,
        };
        let near = self.near_at(at, self.view.width, self.view.rows);
        let first = self.first(&near, self.view.rows);
        let row = match to {
            Reach::Row(n) => {
                let row = near.rows.iter().rposition(|row| self.begins(row) <= n);
                Some(row.unwrap_or(0))
            }
            Reach::Above => first.checked_sub(1),
            Reach::Below => Some(first + self.view.rows.max(1)).filter(|r| *r < near.rows.len()),
        };
        match row {
            Some(row) => self.nearest(&near, row, cell.into()),
            None if to == Reach::Above => 0,
            None => self.all.text.len(),
        }
    }

    /// What a click at a place takes. Beyond the last letter of a line that is nothing, but three
    /// clicks take the line there, too.
    fn taken(&self, at: usize, grain: Grain) -> Range<usize> {
        let line = self.line(at);
        if grain == Grain::Line {
            return line;
        }
        if at >= line.end {
            return at..at;
        }
        if grain == Grain::Letter || self.folded(at) {
            return at..self.step_from(at, true);
        }
        let (near, (piece, _)) = (self.stretch(at), self.piece(at));
        let start = near.start.max(piece.start);
        let end = near.end.min(piece.end).min(line.end);
        let word = word_at(&self.all.text[start..end], at - start);
        self.settle_back(start + word.start)..self.settle(start + word.end)
    }

    // ---- What it looks like ----

    /// Remembers the rows that the person sees, before anything moves the cursor among them.
    fn hold(&mut self, width: usize, rows: usize) {
        let near = self.near(width, rows);
        let top = self.begins(&near.rows[self.first(&near, rows)]);
        self.view = View { width, rows, top };
    }

    /// The first of the rows to draw. It changes only when the cursor would leave them.
    fn first(&self, near: &Near<'_>, rows: usize) -> usize {
        let (all, row) = (&near.rows, near.row);
        let show = rows.clamp(1, all.len());
        let top = all
            .iter()
            .rposition(|row| self.begins(row) <= self.view.top);
        let top = top.unwrap_or(0).clamp((row + 1).saturating_sub(show), row);
        top.min(all.len() - show)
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
            from: self.from,
            view: self.view,
            one_line: self.one_line,
            ..Self::default()
        };
        if copy.insert(words) {
            copy.soft = self.here().start..copy.at;
        }
        copy
    }

    /// The rows to draw: at most `cx.rows` of them, with the cursor. An empty field shows
    /// `hint`. `name` is the key of the rows.
    pub fn lines(&self, name: &str, hint: &str, cx: &Cx) -> Vec<Line> {
        let width = room(cx);
        let count = usize::from(cx.rows.max(1));
        let mut near = self.near(width, count);
        let mut top = self.first(&near, count);
        // When the list takes the cursor, a blank last line can make a draft look empty.
        // Show a row with text without moving the cursor that Esc returns to.
        let mut visible = near.rows[top..].iter().take(count).flatten();
        let letter = |c: char| !c.is_whitespace();
        if !cx.focused
            && !self.is_empty()
            && !visible.any(|u| matches!(u.kind, Kind::Letter | Kind::Fold))
            && let Some(at) = self.text()[..self.at]
                .rfind(letter)
                .or_else(|| self.text().find(letter))
        {
            near = self.near_at(self.settle_back(at), width, count);
            top = self.first(&near, count);
        }
        let Near { rows, row, col, .. } = near;
        let show = usize::from(cx.rows).clamp(1, rows.len());
        let held = self.selection().filter(|_| cx.focused);
        let tone = |soft| if soft { Tone::Dim } else { Tone::Text };
        let line = |r: usize| {
            let mut left = Vec::new();
            let (mut text, mut cells, mut soft) = (String::new(), 0, false);
            let mut selected = None::<Range<usize>>;
            for unit in &rows[r] {
                if self.soft.contains(&unit.at) != soft {
                    left.push(Piece::new(tone(soft), mem::take(&mut text)));
                    soft = !soft;
                }
                // Spaces may hang past the edge, where nothing is drawn.
                let fits = unit.cells.min(width.saturating_sub(cells));
                if held.as_ref().is_some_and(|held| held.contains(&unit.at)) {
                    // A line end takes a cell, so that an empty line shows that it is selected.
                    let wide = if unit.kind == Kind::Break { 1 } else { fits };
                    let start = cells.min(width);
                    selected.get_or_insert(start..start).end = start + wide;
                }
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
            if here && held.is_some() {
                selected.get_or_insert(0..0);
            }
            let begins = self.begins(&rows[r]);
            let join = match self.all.text[..begins].chars().next_back() {
                None | Some('\n') => Join::Line,
                Some(last) if last.is_whitespace() => Join::Space,
                Some(_) => Join::Word,
            };
            Line {
                cursor: here.then_some(col.min(width) as u16),
                selected: selected.map(|cells| cells.start as u16..cells.end as u16),
                marked: here,
                edge: (r == top).then_some(FIELD),
                tap: Some(Tap(format!("row:{begins}"))),
                join,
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
        let Bit {
            text,
            folds,
            of,
            kept,
        } = &self.all;
        let at = self.at;
        serde_json::json!({ "text": text, "folds": folds, "of": of, "kept": kept, "at": at })
    }

    /// Takes back what [`Field::save`] gave. Anything else changes nothing.
    pub fn restore(&mut self, saved: serde_json::Value) {
        /// Parts of a text, in order. If one of them is damaged, there are none.
        fn parts<T: DeserializeOwned>(
            saved: &serde_json::Value,
            text: &str,
            place: impl Fn(&T) -> &Range<usize>,
        ) -> Vec<T> {
            let mut all = Vec::<T>::deserialize(saved).unwrap_or_default();
            let mut end = 0;
            let sound = all.iter().map(place).all(|part| {
                let after = part.start >= end && part.start < part.end;
                end = part.end;
                after && text.get(part.clone()).is_some()
            });
            if !sound {
                all.clear();
            }
            all
        }
        let Some(text) = saved["text"].as_str() else {
            return;
        };
        let mut all = Bit::plain(self.clean(text));
        if all.text.len() > MOST {
            return;
        }
        // Whatever is damaged, the words are worth more than what is known about them.
        if all.text == text {
            all.folds = parts(&saved["folds"], text, |fold| fold);
            all.of = parts(&saved["of"], text, |of: &Mark| &of.part);
            all.kept = parts(&saved["kept"], text, |name: &Mark| &name.part);
        }
        *self = Self {
            all,
            one_line: self.one_line,
            ..Self::default()
        };
        self.at = self.settle(saved["at"].as_u64().map_or(usize::MAX, |n| n as usize));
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
        if !text.is_empty() && self.change(self.here(), Bit::plain(text), true) {
            Typed::Changed
        } else {
            Typed::Moved
        }
    }

    /// The selection, or what stands between the cursor and another place.
    fn up_to(&self, to: usize) -> Range<usize> {
        self.selection().unwrap_or(self.at.min(to)..self.at.max(to))
    }

    /// Deletes the selection, or else a letter beside the cursor.
    fn delete(&mut self, to: usize) -> Typed {
        let part = self.up_to(to);
        if part.is_empty() {
            return Typed::Moved;
        }
        // Letters deleted to the left, one after another, come back together.
        let typing = to < self.at && self.selection().is_none() && !self.folded(part.start);
        self.change(part, Bit::default(), typing);
        Typed::Changed
    }

    /// The same, and keeps the text for Ctrl+Y. What the cuts before it took stays with it.
    fn cut_to(&mut self, to: usize, clipboard: bool, last: Last) -> Typed {
        let part = self.up_to(to);
        if part.is_empty() {
            self.last = last;
            return Typed::Moved;
        }
        let leftward = part.start < self.at && self.selection().is_none();
        let mut gone = self.part(part.clone());
        self.change(part, Bit::default(), false);
        let outside = self.sessions(0..self.all.text.len());
        let outside: Vec<_> = outside.map(str::to_owned).collect();
        let goes_on = last == Last::Cut(true);
        if !matches!(last, Last::Cut(_)) {
            self.cut = Cut::default();
        }
        if clipboard {
            if !goes_on {
                self.clip = Cut::default();
            }
            // Each of these goes on to the right, whatever other keys cut on the left meanwhile.
            self.clip.bit.add(gone.clone());
            self.clip.rest = outside.clone();
        }
        if leftward {
            gone.add(mem::take(&mut self.cut.bit));
            self.cut.bit = gone;
        } else {
            self.cut.bit.add(gone);
        }
        // Together they may have taken all of a request.
        self.cut.rest = outside;
        (self.last, self.fresh) = (Last::Cut(goes_on || clipboard), Some(clipboard));
        Typed::Changed
    }

    /// Without a selection nothing happens. The key belongs to the field all the same, so that
    /// pressing it once more doesn't lead anywhere else.
    fn cut_selection(&mut self) -> Typed {
        if self.selection().is_none() {
            return Typed::Moved;
        }
        self.cut_to(self.at, true, Last::Other)
    }

    /// Puts back what was cut last, as it was.
    fn put_back(&mut self) -> Typed {
        let mut bit = self.cut.bit.clone();
        if self.one_line {
            // Each line end is a space then, so every letter keeps its place.
            (bit.text, bit.folds) = (self.clean(&bit.text), Vec::new());
        }
        bit.of = self.brought(&self.cut);
        if bit.text.is_empty() || !self.change(self.here(), bit, false) {
            return Typed::Moved;
        }
        Typed::Changed
    }

    /// The marks that a cut brings along. A whole request has them wherever it goes. A piece of one
    /// has them only among other words of that request, so that a file name out of it doesn't give
    /// its limits to another one.
    fn brought(&self, cut: &Cut) -> Vec<Mark> {
        let comes = |mark: &&Mark| {
            let mut here = self.sessions(0..self.all.text.len());
            !cut.rest.contains(&mark.of) || here.any(|one| one == mark.of)
        };
        cut.bit.of.iter().filter(comes).cloned().collect()
    }

    /// Changes a part the way an editor does, which doesn't tell what became of each letter. So
    /// what stands in the place of a closed request's words belongs to that request, too.
    fn rework(&mut self, part: Range<usize>, text: &str) -> bool {
        let mut new = Bit::plain(text);
        let session = self.sessions(part.clone()).next();
        if let Some(session) = session.filter(|_| !is_blank(text)) {
            new.of.push(Mark {
                of: session.to_owned(),
                part: 0..text.len(),
            });
        }
        self.change(part, new, false)
    }

    /// Puts something in the place of a part, with the marks that it brings along.
    fn change(&mut self, part: Range<usize>, new: Bit, typing: bool) -> bool {
        if self.all.text.len() - part.len() + new.text.len() > MOST {
            return false;
        }
        let (start, before) = (part.start, self.at);
        self.changes += 1;
        self.last = Last::Other;
        self.let_go();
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
        let letters = new.text.len();
        let of = swap_marks(&mut self.all.of, &part, &new.of, letters);
        let kept = swap_marks(&mut self.all.kept, &part, &new.kept, letters);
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
        Bit {
            text,
            folds: gone,
            of,
            kept,
        }
    }

    /// A copy of a part, with its folds and marks.
    fn part(&self, part: Range<usize>) -> Bit {
        let inside = |f: &&Range<usize>| part.start <= f.start && f.end <= part.end;
        let folds = self.all.folds.iter().filter(inside);
        Bit {
            text: self.all.text[part.clone()].to_owned(),
            folds: folds
                .map(|f| f.start - part.start..f.end - part.start)
                .collect(),
            of: marks(&self.all.of, part.clone(), 0).collect(),
            kept: marks(&self.all.kept, part, 0).collect(),
        }
    }

    fn undo(&mut self) -> Typed {
        self.let_go();
        let Some(mut step) = self.undo.pop_back() else {
            return Typed::Moved;
        };
        self.column = None;
        step.new = self.swap(step.start..step.start + step.new.text.len(), &step.old);
        self.at = step.before;
        self.redo.push(step);
        // The next letter begins a step of its own.
        if let Some(last) = self.undo.back_mut() {
            last.typing = false;
        }
        Typed::Changed
    }

    fn redo(&mut self) -> Typed {
        self.let_go();
        let Some(mut step) = self.redo.pop() else {
            return Typed::Moved;
        };
        self.column = None;
        step.old = self.swap(step.start..step.start + step.old.text.len(), &step.new);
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

    /// The last place at or before `at` where the cursor may stand.
    fn settle_back(&self, at: usize) -> usize {
        match self.settle(at) {
            next if next > at => self.step_from(next, false),
            // A tap can refer to a longer draft that dictation has since replaced.
            next => next,
        }
    }

    /// One letter or fold to the left or right.
    fn step(&self, right: bool) -> usize {
        self.step_from(self.at, right)
    }

    fn step_from(&self, at: usize, right: bool) -> usize {
        let near = self.stretch(at);
        let mut folds = self.all.folds.iter();
        if right {
            if let Some(fold) = folds.find(|f| f.start == at) {
                return fold.end;
            }
            let mut letters = self.all.text[at..near.end].graphemes(true);
            at + letters.next().map_or(0, str::len)
        } else {
            if let Some(fold) = folds.find(|f| f.end == at) {
                return fold.start;
            }
            let mut letters = self.all.text[near.start..at].graphemes(true);
            at - letters.next_back().map_or(0, str::len)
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
            let mut next = start;
            let letters = letters(&text[start..end]).map(move |(s, cells)| {
                let (kind, cells) = match s {
                    "\n" => (Kind::Break, 0),
                    "\t" => (Kind::Space, 4),
                    s if s.chars().all(char::is_whitespace) => (Kind::Space, cells.max(1)),
                    _ => (Kind::Letter, cells),
                };
                let at = next;
                next += s.len();
                Unit {
                    at,
                    shown: s.into(),
                    cells,
                    kind,
                }
            });
            let folded = fold.map(|f| {
                let shown: String = label(&text[f.clone()]).chars().take(width).collect();
                Unit {
                    at: f.start,
                    cells: shown.width(),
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
        self.near_at(self.at, width, more)
    }

    fn near_at(&self, at: usize, width: usize, more: usize) -> Near<'_> {
        let (own, mut ends) = self.piece(at);
        let (mut start, mut end) = (own.start, own.end);
        let mut rows = self.wrap(own, ends, width);
        let (mut row, col) = Self::place(&rows, at);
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
    fn place(rows: &[Vec<Unit<'_>>], at: usize) -> (usize, usize) {
        let mut cells = 0;
        for (r, row) in rows.iter().enumerate() {
            cells = 0;
            for unit in row {
                if unit.at == at {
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
        foot: true,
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

    fn shift(key: Key) -> Key {
        Key { shift: true, ..key }
    }

    fn type_all(field: &mut Field, text: &str) {
        for c in text.chars() {
            field.key(plain(Code::Char(c)), &CX);
        }
    }

    /// The text with `|` where the cursor stands, and with brackets around what is selected.
    fn shown(field: &Field) -> String {
        let held = field.selection();
        let ends = field.text().char_indices().map(|(i, c)| (i, Some(c)));
        let mut shown = String::new();
        for (i, letter) in ends.chain([(field.text().len(), None)]) {
            let marks = [
                ('[', held.as_ref().is_some_and(|h| h.start == i)),
                ('|', field.at() == i),
                (']', held.as_ref().is_some_and(|h| h.end == i)),
            ];
            shown.extend(marks.iter().filter(|(_, here)| *here).map(|(mark, _)| mark));
            shown.extend(letter);
        }
        shown
    }

    /// A field that [`shown`] shows like this.
    fn like(marked: &str) -> Field {
        let is_mark = |c: char| "[|]".contains(c);
        let place = |mark| {
            let before = &marked[..marked.find(mark)?];
            Some(before.replace(is_mark, "").len())
        };
        let mut field = with(&marked.replace(is_mark, ""));
        field.at = place('|').unwrap();
        field.from = place('[').map(|start| match start == field.at {
            true => place(']').unwrap(),
            false => start,
        });
        assert_eq!(shown(&field), marked);
        field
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

    // [screen.select]
    #[test]
    fn shift_selects_and_the_next_key_acts_on_the_selection() {
        let word = |code| shift(alt(code));
        let end = |code| Key {
            ctrl: true,
            ..shift(plain(code))
        };
        for (before, key, after) in [
            ("one |two", shift(plain(Code::Right)), "one [t|]wo"),
            ("one |two", shift(plain(Code::Left)), "one[| ]two"),
            ("one [t|]wo", shift(plain(Code::Left)), "one |two"),
            ("one two|", word(Code::Left), "one [|two]"),
            ("|one two", word(Code::Right), "[one|] two"),
            ("one tw|o", shift(plain(Code::Home)), "[|one tw]o"),
            ("o|ne\ntwo", shift(plain(Code::End)), "o[ne|]\ntwo"),
            (
                "one two\nth|ree",
                shift(plain(Code::Up)),
                "on[|e two\nth]ree",
            ),
            ("o|ne\ntwo", shift(plain(Code::Down)), "o[ne\nt|]wo"),
            // There is no row to go to, so the rest of this one follows.
            ("on|e", shift(plain(Code::Up)), "[|on]e"),
            ("on|e", shift(plain(Code::Down)), "on[e|]"),
            ("one\ntw|o", end(Code::Home), "[|one\ntw]o"),
            ("o|ne\ntwo", end(Code::End), "o[ne\ntwo|]"),
            ("one\nt|wo", plain(Code::All), "[one\ntwo|]"),
            // Without Shift, the cursor goes on from the side that the key points to.
            ("one [two|] three", plain(Code::Left), "one |two three"),
            ("one [two|] three", plain(Code::Right), "one two| three"),
            ("one [|two] three", plain(Code::Right), "one two| three"),
            ("one [two|] three", alt(Code::Left), "|one two three"),
            ("one [|two] three", alt(Code::Right), "one two three|"),
            ("one [|two] three", plain(Code::End), "one two three|"),
            ("one\n[two|]", plain(Code::Up), "|one\ntwo"),
            ("[|one]\ntwo", plain(Code::Down), "one\ntwo|"),
            // A letter takes its place, and a key that deletes takes nothing else.
            ("one [two|] three", plain(Code::Char('x')), "one x| three"),
            ("one [two|] three", ctrl('j'), "one \n| three"),
            ("one [|two] three", plain(Code::Backspace), "one | three"),
            ("one [two|] three", plain(Code::Delete), "one | three"),
            ("one [two|] three", ctrl('d'), "one | three"),
            ("one |two", ctrl('d'), "one |wo"),
            ("one [two|] three", ctrl('w'), "one | three"),
            ("one [two|] three", ctrl('k'), "one | three"),
            ("one [two|] three", ctrl('u'), "one | three"),
            ("one [two|] three", ctrl('x'), "one | three"),
            ("one [two|] three", plain(Code::Cut), "one | three"),
        ] {
            let mut field = like(before);
            assert_ne!(field.key(key, &CX), Typed::Pass, "{before} {key:?}");
            assert_eq!(shown(&field), after, "{before} {key:?}");
        }
        // Another key may do something with the text, and the selection waits for it.
        let mut field = like("one [two|]");
        for key in [plain(Code::Enter), plain(Code::Tab), ctrl('s')] {
            assert_eq!(field.key(key, &CX), Typed::Pass);
            assert_eq!(field.selected(), Some("two"));
        }
        // At the edge, a selection ends before the key goes on to what stands there.
        let mut field = like("[one|] two");
        assert_eq!(field.key(plain(Code::Up), &CX), Typed::Moved);
        assert_eq!(shown(&field), "|one two");
        assert_eq!(field.key(plain(Code::Up), &CX), Typed::Pass);
        // Without a selection there is nothing to cut, and the key leads nowhere else.
        for key in [ctrl('x'), plain(Code::Cut)] {
            assert_eq!(field.key(key, &CX), Typed::Moved);
            assert_eq!(
                (shown(&field).as_str(), field.take_cut()),
                ("|one two", None)
            );
        }
        assert_eq!(field.key(plain(Code::Copy), &CX), Typed::Pass);
        assert_eq!(Field::default().key(plain(Code::All), &CX), Typed::Pass);
    }

    #[test]
    fn what_took_the_place_of_a_selection_goes_back_in_one_step() {
        let mut field = like("fix [the test|] now");
        type_all(&mut field, "it");
        assert_eq!(shown(&field), "fix it| now");
        field.key(ctrl('z'), &CX);
        // It isn't selected again, so writing on can't take it a second time.
        assert_eq!(shown(&field), "fix the test| now");
        field.key(ctrl('y'), &CX);
        assert_eq!(shown(&field), "fix it| now");

        let mut field = like("fix [the test|] now");
        assert!(field.paste("a log"));
        assert_eq!(shown(&field), "fix a log| now");
        // What the voice hears takes its place, too, and until then only the drawing shows it.
        let field = like("fix [|the test] now");
        assert_eq!(field.sides(), ("fix ", " now"));
        let copy = field.with("it");
        assert_eq!((copy.text(), copy.soft.clone()), ("fix it now", 4..6));
        assert_eq!(field.selected(), Some("the test"));
        // Late words don't touch a selection elsewhere in the text.
        let mut field = like("say at a test, then [go|]");
        assert!(field.mend(4..13, Cut::plain("Add a test")));
        assert_eq!(shown(&field), "say Add a test, then [go|]");
        assert!(field.mend(16..22, Cut::plain("so g")));
        assert_eq!(shown(&field), "say Add a test, so go|");
    }

    // [screen.select]
    #[test]
    fn ctrl_a_twice_and_ctrl_k_cut_everything_and_ctrl_y_puts_it_back() {
        let mut field = like("first line\nsecond line\nthird line|");
        field.key(ctrl('a'), &CX);
        assert_eq!(shown(&field), "first line\nsecond line\n|third line");
        field.key(ctrl('a'), &CX);
        assert_eq!(shown(&field), "[first line\nsecond line\nthird line|]");
        field.key(ctrl('k'), &CX);
        assert!(field.is_empty());
        let (cut, clipboard) = field.take_cut().unwrap();
        assert_eq!(cut.text(), "first line\nsecond line\nthird line");
        assert_eq!(clipboard.as_ref(), Some(&cut));
        assert_eq!(field.take_cut(), None, "it comes once");
        field.key(ctrl('y'), &CX);
        assert_eq!(shown(&field), "first line\nsecond line\nthird line|");
        // Any other key in between, and it only goes to the start again.
        for key in [plain(Code::Right), plain(Code::Char('x')), ctrl('e')] {
            let mut field = like("one\ntwo|");
            field.key(ctrl('a'), &CX);
            field.key(key, &CX);
            field.key(ctrl('a'), &CX);
            assert_eq!(field.selection(), None);
            assert_eq!(field.at(), 4);
        }
        // A third one leaves the selection at its start.
        let mut field = like("one\ntwo|");
        for _ in 0..3 {
            field.key(ctrl('a'), &CX);
        }
        assert_eq!(shown(&field), "|one\ntwo");
    }

    // [screen.select]
    #[test]
    fn what_ctrl_u_and_ctrl_w_took_stays_off_the_clipboard_among_other_cuts() {
        for (keys, all, on_it) in [
            ("wk", "secret three", " three"),
            ("kw", "secret three", " three"),
            ("uk", "one secret three", " three"),
            ("ku", "one secret three", " three"),
            ("kwk", "secret three\n", " three\n"),
        ] {
            let mut field = like("one secret| three\nfour");
            let (mut cut, mut clipboard) = (Cut::default(), None);
            for key in keys.chars() {
                field.key(ctrl(key), &CX);
                let (now, copied) = field.take_cut().unwrap();
                (cut, clipboard) = (now, copied.or(clipboard));
            }
            assert_eq!(
                (cut.text(), clipboard.as_ref().map(Cut::text)),
                (all, Some(on_it)),
                "{keys}"
            );
        }
    }

    // [screen.select]
    #[test]
    fn cuts_in_a_row_add_up_and_only_some_go_to_the_clipboard() {
        let mut field = like("|one\ntwo\nthree");
        for want in ["one", "one\n", "one\ntwo"] {
            field.key(ctrl('k'), &CX);
            let (cut, clipboard) = field.take_cut().unwrap();
            assert_eq!((cut.text(), clipboard.as_ref()), (want, Some(&cut)));
        }
        field.key(plain(Code::End), &CX);
        field.key(ctrl('e'), &CX);
        assert_eq!(shown(&field), "|\nthree");
        // The key moved the cursor, so this cut begins anew. To the left, it goes in front.
        let mut field = like("fix the upload test|");
        for want in ["test", "upload test"] {
            field.key(ctrl('w'), &CX);
            let (cut, clipboard) = field.take_cut().unwrap();
            assert_eq!((cut.text(), clipboard), (want, None));
        }
        field.key(plain(Code::Left), &CX);
        field.key(alt(Code::Backspace), &CX);
        assert_eq!(field.take_cut().unwrap().0.text(), "the");
        assert_eq!(shown(&field), "fix | ");
        field.key(ctrl('u'), &CX);
        let (_, clipboard) = field.take_cut().unwrap();
        assert_eq!(clipboard, None, "it makes room for a paste");
        // Letters deleted one by one leave what was cut alone, and so does a cut of nothing.
        field.key(plain(Code::Delete), &CX);
        field.key(ctrl('k'), &CX);
        assert_eq!(field.take_cut(), None);
        // While there is something to redo, Ctrl+Y does that.
        let mut field = like("one two|");
        field.key(ctrl('w'), &CX);
        field.key(ctrl('z'), &CX);
        assert!(field.redoes());
        for want in ["one |", "one two|"] {
            field.key(ctrl('y'), &CX);
            assert_eq!(shown(&field), want);
        }
    }

    // [screen.select]
    #[test]
    fn a_cut_keeps_its_labels_and_goes_into_another_field() {
        let mut field = with("Read this: ");
        field.paste(&"a line\n".repeat(12));
        type_all(&mut field, "Fix it");
        let rows = drawn(&field, 60, 9).0;
        assert_eq!(rows, ["Read this: [paste · 12 lines]Fix it"]);
        let whole = field.text().to_owned();
        field.key(plain(Code::All), &CX);
        assert_eq!(field.copy().unwrap().text(), whole);
        field.key(ctrl('x'), &CX);
        let (cut, _) = field.take_cut().unwrap();
        for before in ["", "And "] {
            let mut other = with(before);
            other.lend(&cut, &cut);
            other.key(ctrl('y'), &CX);
            assert_eq!(other.text(), format!("{before}{whole}"));
            assert_eq!(drawn(&other, 60, 9).0, [format!("{before}{}", rows[0])]);
        }
        let mut search = Field::one_line();
        search.lend(&cut, &cut);
        search.key(ctrl('y'), &CX);
        assert_eq!(search.text(), whole.replace('\n', " "));
        assert!(search.all.folds.is_empty());
    }

    // [screen.select]
    #[test]
    fn a_drag_takes_what_lies_under_both_ends() {
        use Grain::{Letter, Line, Word};
        let at = |text: &str, find: &str| {
            let (row, line) = text
                .lines()
                .enumerate()
                .find(|(_, line)| line.contains(find))
                .unwrap();
            (row, line[..line.find(find).unwrap()].width() as u16)
        };
        let text = "fix the flaky upload\nsee src/main.rs now\n\nthen 修复 it";
        for (grain, from, to, want) in [
            (Letter, "the", "flaky", Some("the f")),
            (Letter, "flaky", "the", Some("the f")),
            (Letter, "fix", "the", Some("fix t")),
            (Letter, "修", "复", Some("修复")),
            (Letter, "upload", "see", Some("upload\ns")),
            (Letter, "fix", "fix", Some("f")),
            (Word, "laky", "laky", Some("flaky")),
            (Word, "laky", "pload", Some("flaky upload")),
            (Word, "laky", "ix", Some("fix the flaky")),
            (Word, "main", "main", Some("src/main.rs")),
            (Word, "main", "ow", Some("src/main.rs now")),
            (Line, "the", "the", Some("fix the flaky upload")),
            (
                Line,
                "main",
                "the",
                Some("fix the flaky upload\nsee src/main.rs now"),
            ),
        ] {
            let mut field = with(text);
            let press = |field: &mut Field, (row, cell): (usize, u16)| {
                let tap = field.lines("f", "", &CX)[row].tap.clone().unwrap();
                assert!(field.tap(&tap, cell, &CX));
                Reach::Row(Field::row_of(&tap).unwrap())
            };
            let row = press(&mut field.clone(), at(text, to));
            press(&mut field, at(text, from));
            field.grab(grain);
            if grain == Letter {
                assert_eq!(field.selected(), None, "a click selects nothing");
            }
            field.drag(row, at(text, to).1);
            assert_eq!(field.selected(), want, "{from} to {to}");
            assert!(!field.drag(row, at(text, to).1), "it stays the same");
            assert!(!field.release(true));
            assert!(!field.drag(row, 0), "the button is up");
            assert_eq!(field.selected(), want, "{from} to {to}");
        }
        // Beyond the end of a line there is no letter to take, and an empty line has none.
        let mut field = with(text);
        let rows: Vec<_> = (field.lines("f", "", &CX).into_iter())
            .map(|line| line.tap.unwrap())
            .collect();
        let row = |n: usize| Reach::Row(Field::row_of(&rows[n]).unwrap());
        field.tap(&rows[0], 38, &CX);
        field.grab(Letter);
        field.drag(row(0), 15);
        assert_eq!(field.selected(), Some("pload"));
        field.drag(row(1), 0);
        assert_eq!(field.selected(), Some("\ns"));
        field.tap(&rows[2], 0, &CX);
        field.grab(Word);
        assert_eq!(field.selected(), None);
        field.drag(row(3), 0);
        assert_eq!(field.selected(), Some("\nthen"));
        // A change from elsewhere ends the drag.
        field.insert("x");
        assert!(!field.drag(row(0), 0));
        // A folded paste is one piece.
        let mut field = with("ab ");
        field.paste(&"y".repeat(1_000));
        field.insert(" cd");
        let tap = field.lines("f", "", &CX)[0].tap.clone().unwrap();
        for grain in [Letter, Word] {
            field.tap(&tap, 6, &CX);
            field.grab(grain);
            field.drag(Reach::Row(0), 8);
            assert_eq!(field.selected().map(str::len), Some(1_000));
        }
        assert_eq!(Field::row_of(&Tap("row:12 answer/3".into())), Some(12));
        assert_eq!(Field::row_of(&Tap("folder row:0".into())), Some(0));
        assert_eq!(Field::row_of(&Tap("open:12".into())), None);
    }

    // [screen.select]
    #[test]
    fn a_click_leaves_the_rows_and_a_drag_past_them_brings_the_next() {
        let lines: Vec<_> = (0..30).map(|n| format!("line {n}")).collect();
        let mut field = with(&lines.join("\n"));
        let view = |field: &Field| drawn(field, 40, 5).0;
        let cx = Cx { rows: 5, ..CX };
        assert_eq!(view(&field), lines[25..]);
        let tap = |field: &mut Field, row: usize, cell| {
            let tap = field.lines("f", "", &cx)[row].tap.clone().unwrap();
            assert!(field.tap(&tap, cell, &cx));
        };
        for row in [0, 4, 2] {
            tap(&mut field, row, 3);
            assert_eq!(view(&field), lines[25..], "row {row}");
        }
        // The cursor moves among the rows before they move.
        for _ in 0..2 {
            field.key(plain(Code::Up), &cx);
        }
        assert_eq!(view(&field), lines[25..]);
        field.key(plain(Code::Up), &cx);
        assert_eq!(view(&field), lines[24..29]);
        for _ in 0..4 {
            field.key(plain(Code::Down), &cx);
        }
        assert_eq!(view(&field), lines[24..29]);

        field.grab(Grain::Letter);
        for n in 1..4 {
            assert!(field.drag(Reach::Above, 0));
            assert_eq!(view(&field), lines[24 - n..29 - n]);
        }
        // Back among the rows, they stay.
        let row = field.lines("f", "", &cx)[3].tap.clone().unwrap();
        field.drag(Reach::Row(Field::row_of(&row).unwrap()), 2);
        assert_eq!(view(&field), lines[21..26]);
        for _ in 0..40 {
            field.drag(Reach::Below, 0);
        }
        assert_eq!(view(&field), lines[25..]);
        assert!(field.selected().unwrap().ends_with("line 29"));
        for _ in 0..40 {
            field.drag(Reach::Above, 9);
        }
        assert!(field.selected().unwrap().starts_with("line 0"));
        // Words that arrive with the text in view keep it there, too.
        tap(&mut field, 3, 0);
        let before = view(&field);
        field.insert("so ");
        assert_eq!(view(&field)[..3], before[..3]);
    }

    // [screen.select]
    #[test]
    fn the_rows_say_which_of_their_cells_are_selected() {
        let cells = |field: &Field, width, rows| {
            let cx = Cx { width, rows, ..CX };
            let lines = field.lines("f", "", &cx).into_iter();
            lines.map(|line| line.selected).collect::<Vec<_>>()
        };
        // A line end takes a cell, so an empty line shows that it is selected.
        let field = like("[ab\n\n修c|]d");
        assert_eq!(cells(&field, 40, 9), [Some(0..3), Some(0..1), Some(0..3)]);
        let field = like("a[b c|]d\ne");
        assert_eq!(cells(&field, 40, 9), [Some(1..4), None]);
        assert_eq!(cells(&like("ab|\ne"), 40, 9), [None, None]);
        // Without the text cursor, a field keeps its selection to itself.
        let cx = Cx {
            focused: false,
            ..CX
        };
        let lines = field.lines("f", "", &cx);
        assert!(lines.iter().all(|line| line.selected.is_none()));
        // The cursor doesn't show, and it stands on a row without a selected cell.
        assert_eq!(cells(&like("[ab\n|]e"), 40, 9), [Some(0..3), Some(0..0)]);
        // Spaces and line ends stay on the pane.
        let field = like("[abcdef    \nabcdefg\n|]");
        let selected = cells(&field, 8, 9);
        assert_eq!(selected, [Some(0..8), Some(0..8), Some(0..0)]);
        // The label of a paste is one piece.
        let mut field = with("ab ");
        field.paste(&"y".repeat(1_000));
        field.key(shift(plain(Code::Left)), &CX);
        let label = "[paste · 1000 letters]".width() as u16;
        assert_eq!(cells(&field, 40, 9), [Some(3..3 + label)]);
    }

    // [screen.widths]
    #[test]
    fn the_label_of_a_paste_ends_with_a_narrow_field() {
        let mut field = Field::default();
        field.paste(&"a line\n".repeat(12));
        for width in 2..30 {
            let rows = drawn(&field, width, 9).0;
            let label = &rows[0];
            assert!("[paste · 12 lines]".starts_with(label.as_str()), "{label}");
            assert!(label.width() < width.into(), "{width} {label}");
        }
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

        // A drag that begins on the label selects it, and a click opens it.
        assert!(field.tap(&Tap("open:11".into()), 0, &CX));
        field.drag(Reach::Row(0), 14);
        assert!(!field.release(false));
        assert_eq!(field.selected(), Some(&*log));
        assert_eq!(drawn(&field, 60, 9).0, [row]);
        assert!(field.tap(&Tap("open:11".into()), 0, &CX));
        assert_eq!(drawn(&field, 60, 9).0, [row], "the button is still down");
        assert!(field.release(true));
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

    // [screen.restart]
    #[test]
    fn a_damaged_part_of_a_closed_request_loses_no_text() {
        use serde_json::json;
        let part = |start: i32, end: i32| json!({ "start": start, "end": end });
        let of = |start, end| json!({ "session": "old", "part": part(start, end) });
        for (folds, marks) in [
            (json!([]), json!([of(0, 99)])),
            (json!([]), json!([of(0, 5)])),
            (json!([]), json!([of(4, 2)])),
            (json!([]), json!([of(3, 3)])),
            (json!([]), json!([of(-1, 3)])),
            (json!([]), json!([of(0, 3), of(2, 4)])),
            (json!([]), json!([of(0, 3), 7])),
            (json!([]), json!([{ "session": "old" }])),
            (json!([]), json!("old")),
            (json!([]), of(0, 6)),
            (json!("all"), json!([])),
            (json!([part(4, 5)]), json!(null)),
            (json!([part(4, 6), part(0, 3)]), json!([])),
        ] {
            let mut field = Field::default();
            field.restore(json!({
                "text": "Fix é", "at": 2, "folds": folds, "of": marks, "kept": marks,
            }));
            assert_eq!((field.text(), field.at()), ("Fix é", 2), "{folds} {marks}");
            assert_eq!(
                (field.session(), field.kept().count(), field.all.folds.len()),
                (None, 0, 0),
                "{folds} {marks}"
            );
            // Then all of it counts.
            field.belongs_to(Some("old".into()));
            assert_eq!(field.all.of[0].part, 0..6);
        }
    }

    // [prompt.names] [screen.restart]
    #[test]
    fn a_name_that_is_text_is_marked_for_as_long_as_its_letters_stand_there() {
        let kept = |field: &Field| {
            let words = |(part, name): (&Range<usize>, &str)| {
                format!(
                    "{} of {name} at {}",
                    &field.text()[part.clone()],
                    part.start
                )
            };
            field.kept().map(words).collect::<Vec<_>>()
        };
        let mut field = Field::default();
        field.insert("/model sonet is slow");
        let changes = field.changes;
        field.keep(0..6, "/model sonet".into());
        // Nobody typed anything, so Ctrl+Z has nothing new to take back.
        assert_eq!((field.changes, field.undo.len()), (changes, 1));
        assert_eq!(kept(&field), ["/model of /model sonet at 0"]);
        // The mark says the same again, or something else.
        field.keep(0..6, "/model".into());
        assert_eq!(kept(&field), ["/model of /model at 0"]);
        field.keep(0..6, "/model sonet".into());

        field.at = 0;
        field.insert("Now ");
        assert_eq!(kept(&field), ["/model of /model sonet at 4"]);
        // Letters in between belong to nobody, and what they part grows together again.
        field.at = 7;
        field.insert("-");
        let parts = ["/mo of /model sonet at 4", "del of /model sonet at 8"];
        assert_eq!(kept(&field), parts);
        let saved = field.save();
        field.key(plain(Code::Backspace), &CX);
        assert_eq!(kept(&field), ["/model of /model sonet at 4"]);
        let mut again = Field::default();
        again.restore(saved);
        assert_eq!(kept(&again), parts);
        // What stands in its place has no mark, and Ctrl+Z brings both back.
        field.replace(4..10, "/model");
        assert_eq!(field.text(), "Now /model sonet is slow");
        assert!(kept(&field).is_empty());
        field.key(ctrl('z'), &CX);
        assert_eq!(kept(&field), ["/model of /model sonet at 4"]);
        field.keep_none();
        assert!(kept(&field).is_empty());
    }

    // [screen.restart]
    #[test]
    fn marks_are_saved_in_the_form_that_other_versions_read() {
        let mut field = Field::default();
        field.insert("/model sonet");
        field.belongs_to(Some("old".into()));
        field.keep(0..6, "/model".into());
        let saved = field.save();
        let part = |end: usize| serde_json::json!({ "start": 0, "end": end });
        let of = serde_json::json!([{ "session": "old", "part": part(12) }]);
        assert_eq!(saved["of"], of);
        let kept = serde_json::json!([{ "session": "/model", "part": part(6) }]);
        assert_eq!(saved["kept"], kept);
    }

    #[test]
    fn a_long_name_in_a_mark_counts_toward_the_size_of_the_undo_steps() {
        let mut field = Field::default();
        field.insert("/model");
        for _ in 0..20 {
            field.keep(0..6, "x".repeat(MOST));
            field.replace(0..6, "/model");
        }
        assert!(
            field.undo.len() <= STEP_BYTES / MOST,
            "{}",
            field.undo.len()
        );
    }

    /// A request from the closed session `old`.
    fn closed(marked: &str) -> Field {
        let mut field = like(marked);
        field.belongs_to(Some("old".into()));
        field
    }

    // [sessions.options] [screen.select]
    #[test]
    fn a_piece_of_a_closed_request_brings_its_limits_only_back_to_that_request() {
        // What is copied, what stands in the other field, and whether it has the limits then.
        for (copied, other, has) in [
            ("[Fix it|]", "Now ", true),
            ("[Fix it|]", "", true),
            ("Fix [it|]", "Now ", false),
            ("Fix [it|]", "  ", false),
            ("Fix [it|]", "", false),
        ] {
            for paste in [false, true] {
                let cut = closed(copied).copy().unwrap();
                let mut field = Field::default();
                field.insert(other);
                field.lend(&cut, &cut);
                if paste {
                    field.paste(cut.text());
                } else {
                    field.put_back();
                }
                assert_eq!(field.text(), format!("{other}{}", cut.text()));
                assert_eq!(field.session().is_some(), has, "{copied} {other:?} {paste}");
                // Beside other words of the request, it is one of them again.
                let mut field = closed("Fix |");
                field.lend(&cut, &cut);
                if paste {
                    field.paste(cut.text());
                } else {
                    field.put_back();
                }
                assert_eq!(field.all.of[0].part, 0..field.text().len(), "{copied}");
            }
        }
    }

    // [sessions.options] [screen.select]
    #[test]
    fn a_closed_request_that_was_cut_line_by_line_comes_back_whole() {
        let mut field = closed("|Fix it\nand test it");
        for (all, has) in [
            ("Fix it", false),
            ("Fix it\n", false),
            ("Fix it\nand test it", true),
        ] {
            field.key(ctrl('k'), &CX);
            let (cut, clip) = field.take_cut().unwrap();
            let clip = clip.unwrap();
            for paste in [false, true] {
                let mut empty = Field::default();
                empty.lend(&cut, &clip);
                if paste {
                    empty.paste(clip.text());
                } else {
                    empty.put_back();
                }
                assert_eq!(empty.text(), all);
                assert_eq!(empty.session().is_some(), has, "{all:?} {paste}");
            }
        }
    }

    // [sessions.options]
    #[test]
    fn what_an_editor_puts_in_the_place_of_a_closed_request_belongs_to_it() {
        // The request, what the editor makes of it, and which words have the limits then.
        for (request, written, own) in [
            ("Fix the upload", "Look at logs", "Look at logs"),
            // Whatever letters the two share by chance, and wherever.
            ("Fix the upload.", "Look at the logs.", "Look at the logs."),
            ("Fix the upload", "Find the login", "Find the login"),
            ("Fix the upload", "Open the thread", "Open the thread"),
            ("Fix it", "Fix now", "Fix now"),
            ("Fix it", "Mend it", "Mend it"),
            ("Fix it", "Fix it now", "Fix it"),
            ("Fix it", "Now fix it", ""),
        ] {
            let mut field = closed(&format!("{request}|"));
            assert!(field.set(written));
            assert_eq!(field.text(), written);
            let own = if own.is_empty() { written } else { own };
            let start = written.find(own).unwrap();
            let [marked] = &field.all.of[..] else {
                panic!("{request:?} {written:?}: {:?}", field.all.of);
            };
            let own = start..start + own.len();
            assert_eq!(marked.part, own, "{request:?} {written:?}");
        }
        // Words that somebody wrote beside it stay their own.
        for (written, own) in [("Then Fix it", 5..11), ("Now Mend it", 4..11)] {
            let mut field = closed("|Fix it");
            field.insert("Now ");
            assert!(field.set(written));
            assert_eq!(field.all.of[0].part, own, "{written}");
        }
    }

    /// Also when only some of the letters came from a closed session, and others from another one,
    /// or when some are a name that is only text.
    // [screen.select] [sessions.options] [prompt.names]
    #[test]
    fn a_cut_that_goes_right_back_changes_nothing() {
        for text in ["LookFix", "Do Fix it", " Fix ", "Do\nFix\n"] {
            let parts = || (0..text.len()).flat_map(|a| (a + 1..=text.len()).map(move |b| a..b));
            for (own, cut) in parts().flat_map(|own| parts().map(move |cut| (own.clone(), cut))) {
                let mut field = Field::default();
                field.insert(text);
                for (of, part) in [("old", own.clone()), ("other", own.end..text.len())] {
                    let of = of.to_owned();
                    mark(&mut field.all.of, Mark { of, part });
                }
                field.keep(own.clone(), "name".into());
                let before = field.all.clone();
                (field.from, field.at) = (Some(cut.start), cut.end);
                field.key(plain(Code::Cut), &CX);
                let gone = field.all.clone();
                // With Command+V the terminal sends what is on the clipboard.
                let clip = field.clip.text().to_owned();
                for pasted in [false, true] {
                    let mut field = field.clone();
                    let about = format!("{own:?} is old, {cut:?} was cut, pasted: {pasted}");
                    if pasted {
                        field.paste(&clip);
                    } else {
                        field.key(ctrl('y'), &CX);
                    }
                    assert_eq!(field.all, before, "{about}");
                    for (key, then) in [('z', &gone), ('z', &before), ('y', &gone)] {
                        field.key(ctrl(key), &CX);
                        assert_eq!(&field.all, then, "{about}, then {key}");
                    }
                }
            }
        }
    }

    #[test]
    fn words_that_come_late_leave_the_cursor_at_its_letter() {
        let mut field = Field::default();
        field.insert("say at a test, then go");
        field.at = "say at a test, th".len();
        assert!(field.mend(4..13, Cut::plain("Add a test")));
        assert_eq!(field.text(), "say Add a test, then go");
        assert_eq!(field.at(), "say Add a test, th".len());
        field.at = 2;
        assert!(field.mend(4..14, Cut::plain("Go")));
        assert_eq!((field.text(), field.at()), ("say Go, then go", 2));

        field.go_back(Cut::plain("say at a test"), 5);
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
            actions in prop::collection::vec((0u8..34, 0usize..7), 1..60),
            width in 12u16..40,
            closed in any::<bool>(),
        ) {
            const LETTERS: [&str; 7] = ["e", "\u{301}", "猫", "👩‍💻", "\n", " ", "🇳"];
            let cx = Cx { width, rows: 5, ..CX };
            let mut field = Field::default();
            // The text before each step that undo knows, and its marks. The first words have both
            // kinds.
            let mut before = Vec::new();
            let mut edited = false;
            if closed {
                field.set(" Fix it\n");
                field.belongs_to(Some("old".into()));
                field.keep(0..field.text().len(), "old".into());
                before.push((String::new(), Vec::new(), Vec::new()));
            }
            for (action, n) in actions {
                // Terminals send a letter of several code points one point at a time.
                let typed = if action <= 5 { LETTERS[n] } else { "-" };
                for c in typed.chars() {
                    let (text, known) = (field.text().to_owned(), field.undo.len());
                    let (of, kept) = (field.all.of.clone(), field.all.kept.clone());
                    edited |= action == 8;
                    match action {
                        0..=5 => { field.key(plain(Code::Char(c)), &cx); }
                        6 if n > 3 => {
                            let clip = field.clip.text().to_owned();
                            field.paste(&clip);
                        }
                        6 => { field.paste("a word, and\tmore\r\n"); }
                        7 => { field.paste(&LETTERS[n].repeat(1_000)); }
                        8 => { field.set(&LETTERS[n].repeat(3)); }
                        9 => {
                            let fold = field.all.folds.first().map_or(0, |f| f.start);
                            field.tap(&Tap(format!("open:{fold}")), 0, &cx);
                            field.release(n % 2 == 0);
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
                        20 => { field.key(plain(Code::Down), &cx); }
                        21 => { field.key(shift(plain(Code::Left)), &cx); }
                        22 => { field.key(shift(plain(Code::Right)), &cx); }
                        23 => { field.key(shift(plain(Code::Up)), &cx); }
                        24 => { field.key(shift(plain(Code::Down)), &cx); }
                        25 => { field.key(shift(alt(Code::Left)), &cx); }
                        26 => { field.key(ctrl('a'), &cx); }
                        27 => { field.key(ctrl('k'), &cx); }
                        28 => { field.key(ctrl('x'), &cx); }
                        29 => { field.insert("word "); }
                        // A click, and after it a drag, which may leave the rows.
                        30 | 31 => {
                            let lines = field.lines("f", "", &cx);
                            let tap = lines[n % lines.len()].tap.clone().unwrap();
                            field.tap(&tap, n as u16 * 3, &cx);
                            field.grab(Grain::of_clicks(n as u8 % 4));
                            let seen: Vec<_> = lines.iter().map(|line| line.tap.clone()).collect();
                            let lines = field.lines("f", "", &cx);
                            let still: Vec<_> = lines.iter().map(|line| line.tap.clone()).collect();
                            prop_assert!(n % 4 > 1 || seen == still, "the click moved the rows");
                        }
                        32 => {
                            let lines = field.lines("f", "", &cx);
                            let row = lines[n % lines.len()].tap.as_ref().and_then(Field::row_of);
                            field.drag(Reach::Row(row.unwrap()), n as u16 * 4);
                        }
                        _ => {
                            let to = if n % 2 == 0 { Reach::Above } else { Reach::Below };
                            field.drag(to, n as u16);
                        }
                    }
                    if field.undo.len() > known {
                        before.push((text, of, kept));
                    } else if field.undo.len() < known {
                        let (text, of, kept) = before.pop().unwrap();
                        prop_assert_eq!((field.text(), &field.all.of), (&*text, &of));
                        prop_assert_eq!(&field.all.kept, &kept);
                    }
                    // The marks are in order, and only on letters that came from there. An editor
                    // can change those of a closed session.
                    for (all, edited) in [(&field.all.of, edited), (&field.all.kept, false)] {
                        let mut end = 0;
                        for of in all {
                            prop_assert!(end <= of.part.start && of.part.start < of.part.end);
                            prop_assert!(end == 0 || end < of.part.start, "two marks touch");
                            end = of.part.end;
                            let words = field.text().get(of.part.clone());
                            let own = |words: &str| words.chars().all(|c| " Fixt\n".contains(c));
                            let own = |words| edited || own(words);
                            prop_assert!(words.is_some_and(own), "{words:?}");
                        }
                    }
                    for place in [Some(field.at()), field.from].into_iter().flatten() {
                        prop_assert_eq!(field.settle(place), place);
                    }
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
                    let shade = line.selected.as_ref();
                    prop_assert!(shade.is_none_or(|s| s.start <= s.end && s.end <= width));
                    prop_assert!(line.cursor.is_none() || shade.is_some() == field.selected().is_some());
                }
            }
            let end = field.all.clone();
            let mut steps = 0;
            while field.key(ctrl('z'), &cx) == Typed::Changed {
                steps += 1;
            }
            prop_assert_eq!(&field.all, &Bit::default());
            for _ in 0..steps {
                field.key(ctrl('y'), &cx);
            }
            prop_assert_eq!(field.all, end);
        }

        // [screen.select]
        #[test]
        fn what_was_cut_goes_back_as_it_was_with_its_folds(
            bits in prop::collection::vec((0usize..6, 0usize..5), 1..10),
            (from, at) in (any::<prop::sample::Index>(), any::<prop::sample::Index>()),
        ) {
            const WORDS: [&str; 6] = ["one two ", "\n", "修复", "👩‍💻", "e\u{301}", "a row\n"];
            let mut field = Field::default();
            for (word, times) in bits {
                // The last two are long enough for a fold.
                field.paste(&WORDS[word].repeat([1, 2, 3, 500, 1_100][times]));
            }
            let len = field.text().len() + 1;
            field.at = field.settle(at.index(len));
            field.from = Some(field.settle(from.index(len)));
            let Some(part) = field.selection() else {
                return Ok(());
            };
            let whole = field.all.clone();
            field.key(ctrl('x'), &CX);
            let (cut, clipboard) = field.take_cut().unwrap();
            prop_assert_eq!(cut.text(), &whole.text[part.clone()]);
            prop_assert_eq!(clipboard.as_ref(), Some(&cut));
            let rest = field.all.clone();
            prop_assert_eq!(rest.text.len() + cut.text().len(), whole.text.len());
            field.key(ctrl('y'), &CX);
            prop_assert_eq!((&field.all, field.at), (&whole, part.end));
            for want in [&rest, &whole] {
                field.key(ctrl('z'), &CX);
                prop_assert_eq!(&field.all, want);
            }
        }
    }
}
