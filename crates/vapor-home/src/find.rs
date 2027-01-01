// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The chapters that a search reads, and lines that show which letters it found.

use crate::view::{CellWidth, Join, Piece, Tone};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use vapor_core::find::{Found, How, Query, SearchCache, Text};
use vapor_proto::home::{Chapter, Session};

/// The chapters of every session, the current one first.
#[derive(Debug, Default)]
pub struct Chapters<'a>(HashMap<&'a str, Vec<&'a Chapter>>);

impl<'a> Chapters<'a> {
    pub fn of(all: impl Iterator<Item = &'a Chapter>) -> Self {
        let mut by_session = HashMap::<_, Vec<_>>::new();
        for chapter in all {
            let chapters = by_session.entry(chapter.session.as_str()).or_default();
            chapters.push(chapter);
        }
        for chapters in by_session.values_mut() {
            chapters.sort_by_key(|chapter| Reverse(chapter.number));
        }
        Self(by_session)
    }

    pub fn get(&self, session: &str) -> &[&'a Chapter] {
        let chapters = self.0.get(session).map(Vec::as_slice);
        chapters.unwrap_or_default()
    }

    /// Search the same ordered chapters in both presentations.
    pub fn find_many(&self, query: &Query, sessions: &[&Session]) -> Vec<Option<Found>> {
        query.find_many(self.rows(sessions))
    }

    pub(crate) fn search(
        &self,
        cache: &mut SearchCache,
        query: &Query,
        sessions: &[&Session],
    ) -> Vec<Option<Found>> {
        cache.find_many(query, self.rows(sessions))
    }

    fn rows<'b>(
        &'b self,
        sessions: &'b [&'b Session],
    ) -> impl Iterator<
        Item = (
            &'b str,
            impl Iterator<Item = (&'b str, &'b str)> + Clone,
            &'b str,
        ),
    > + Clone {
        sessions.iter().map(|session| {
            let chapters = self.get(&session.id).iter();
            let texts = chapters.map(|chapter| (&*chapter.title, &*chapter.summary));
            (&*session.title, texts, &*session.summary)
        })
    }
}

/// A line of text that knows which of its letters matched.
#[derive(Debug, Default)]
pub struct Marked {
    text: String,
    marks: Vec<Range<usize>>,
}

/// Bytes refer to complete graphemes, including when a match spans
/// script boundaries. Hosts convert to their own text system at paint.
#[cfg(feature = "desktop")]
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Excerpt {
    pub text: String,
    pub ranges: Vec<[usize; 2]>,
}

impl Marked {
    pub(crate) fn width(&self) -> usize {
        self.text.width()
    }

    #[cfg(feature = "desktop")]
    pub fn excerpt(self, shorten: bool) -> Excerpt {
        let mut start = 0;
        let mut end = self.text.len();
        if shorten && let Some(hit) = self.marks.first() {
            start = self.text[..hit.start]
                .grapheme_indices(true)
                .rev()
                .nth(15)
                .map_or(0, |(at, _)| at);
            if let Some((at, _)) = self.text[start..].grapheme_indices(true).nth(120) {
                end = start + at;
            }
        }
        let mut text = String::new();
        if start > 0 {
            text.push('…');
        }
        let pad = text.len();
        text.push_str(&self.text[start..end]);
        if end < self.text.len() {
            text.push('…');
        }
        let mut ranges: Vec<[usize; 2]> = Vec::new();
        for hit in self.marks {
            let a = hit.start.max(start);
            let b = hit.end.min(end);
            if b <= a {
                continue;
            }
            let range = [a - start + pad, b - start + pad];
            if let Some(last) = ranges.last_mut()
                && last[1] >= range[0]
            {
                last[1] = last[1].max(range[1]);
            } else {
                ranges.push(range);
            }
        }
        Excerpt { text, ranges }
    }

    /// Adds words that aren't part of the search.
    #[must_use]
    pub fn plain(mut self, words: &str) -> Self {
        self.text.push_str(words);
        self
    }

    /// Adds a text that was searched. `how` is the way in which its session matched.
    #[must_use]
    pub fn searched(mut self, text: &str, kind: Text, query: &Query, how: How) -> Self {
        let from = self.text.len();
        let mut marks = query.marks(text, kind, how);
        // A match can be a single code point of a joined emoji. Changing
        // color inside it would turn a two-cell glyph into several glyphs.
        if !text.is_ascii() {
            let mut letters = text.grapheme_indices(true).peekable();
            for mark in &mut marks {
                while let Some(&(at, letter)) = letters.peek() {
                    let end = at + letter.len();
                    if (at..end).contains(&mark.start) {
                        mark.start = at;
                    }
                    if mark.end <= end {
                        mark.end = end;
                        break;
                    }
                    letters.next();
                }
            }
        }
        self.marks.extend(
            marks
                .into_iter()
                .map(|mark| from + mark.start..from + mark.end),
        );
        self.text.push_str(text);
        self
    }

    /// The line in pieces. It starts shortly before the first match when that wouldn't fit
    /// into `room` cells otherwise.
    pub fn pieces(&self, tone: Tone, room: usize) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let at = self.start(room);
        if at > 0 {
            pieces.push(Piece::new(tone, "…"));
        }
        pieces.extend(self.between(at..self.text.len(), tone));
        pieces
    }

    /// The line in at most `most` rows, each with how it goes on from the one above. When its
    /// first match is further down, they end with the row that has it.
    pub fn rows(&self, tone: Tone, width: usize, most: usize) -> Vec<(Vec<Piece>, Join)> {
        if most == 0 || width == 0 || self.text.is_empty() {
            return Vec::new();
        }
        // A one-row match may need both ellipses on the same line.
        if most == 1 || width < 3 {
            return vec![(self.last(tone, 0, width), Join::Line)];
        }
        // Each edge row can have one ellipsis.
        let rows = wrapped(&self.text, width - 1);
        let first = self.marks.first().map_or(0, |mark| mark.start);
        let at = rows.iter().position(|row| first < row.end);
        let from = (at.unwrap_or_default() + 1).saturating_sub(most);
        let to = rows.len().min(from + most);
        let missing = |some: bool| some.then(|| Piece::new(tone, "…"));
        let row = |n: usize| {
            let before = missing(n == from && from > 0);
            let words = self.between(rows[n].clone(), tone);
            let after = missing(n + 1 == to && to < rows.len());
            let begins = rows[n].start;
            let join = match n.checked_sub(1).filter(|_| n > from) {
                None => Join::Line,
                // The row above can end in the blank before a long word.
                Some(above) if rows[above].end < begins => Join::Space,
                Some(_) if self.text[..begins].ends_with(' ') => Join::Space,
                Some(_) => Join::Word,
            };
            (before.into_iter().chain(words).chain(after).collect(), join)
        };
        (from..to).map(row).collect()
    }

    /// One line shares its cells with the age and project. The other has
    /// the whole width. Keep search offsets and whether a word continues.
    pub(crate) fn title(
        &self,
        tone: Tone,
        first: usize,
        next: usize,
    ) -> (Vec<Piece>, Option<(Vec<Piece>, Join)>) {
        if next > 0 && first > 0 && self.text.width() > first {
            let mut end = prefix(&self.text, first);
            if !self.text[end..].starts_with(char::is_whitespace)
                && let Some(space) = self.text[..end].rfind(char::is_whitespace)
                && space > 0
                && self.text[space..]
                    .split_whitespace()
                    .next()
                    .is_some_and(|w| w.width() <= next)
            {
                end = space;
            }
            let from = self.text.len() - self.text[end..].trim_start().len();
            let to = self.text[..end].trim_end().len();
            let top = self.between(0..to, tone);
            if from < self.text.len() {
                let join = if from == to { Join::Word } else { Join::Space };
                return (top, Some((self.last(tone, from, next), join)));
            }
        }
        (self.last(tone, 0, first), None)
    }

    /// When the list is full, the end often tells two similar titles apart.
    /// In searches the matched words take priority over both ends.
    fn last(&self, tone: Tone, from: usize, width: usize) -> Vec<Piece> {
        let text = &self.text[from..];
        if text.width() <= width {
            return self.between(from..self.text.len(), tone);
        }
        if width == 0 {
            return Vec::new();
        }
        let (head, tail) = title_ends(text, width);
        // Keep the entire destination when the suffix contains the match.
        if let Some(hit) = self.marks.iter().find(|m| m.end > from)
            && hit.start < from + tail
        {
            let start = if self.text[from..hit.end].width() <= width {
                from
            } else {
                from.max(hit.start)
            };
            let before = start > from && width > 1;
            let room = width - usize::from(before);
            let rest = &self.text[start..];
            let after = rest.width() > room && self.text[start..hit.end].width() < room;
            let end = start + prefix(rest, room - usize::from(after));
            let mut row = self.between(start..end, tone);
            if before {
                row.insert(0, Piece::new(tone, "…"));
            }
            if after {
                row.push(Piece::new(tone, "…"));
            }
            return row;
        }
        let mut row = self.between(from..from + head, tone);
        row.push(Piece::new(tone, "…"));
        row.extend(self.between(from + tail..self.text.len(), tone));
        row
    }

    /// Highlight a formatted row without replacing its emphasis or link targets
    /// on either side of the match. A match can cross multiple pieces.
    pub(crate) fn highlight(&self, pieces: &mut Vec<Piece>) {
        if self.marks.is_empty() {
            return;
        }
        let mut at = 0;
        for piece in std::mem::take(pieces) {
            let Piece::Text { text, tone, tap } = piece else {
                pieces.push(piece);
                continue;
            };
            let next = at + text.len();
            debug_assert_eq!(self.text.get(at..next), Some(text.as_str()));
            for mut part in self.between(at..next, tone) {
                if let Piece::Text { tap: target, .. } = &mut part {
                    target.clone_from(&tap);
                }
                pieces.push(part);
            }
            at = next;
        }
    }

    /// A part of the line in pieces.
    fn between(&self, part: Range<usize>, tone: Tone) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let mut at = part.start;
        for mark in &self.marks {
            let (start, end) = (mark.start.max(at), mark.end.min(part.end));
            if start >= end {
                continue;
            }
            if at < start {
                pieces.push(Piece::new(tone, &self.text[at..start]));
            }
            pieces.push(Piece::new(Tone::Match, &self.text[start..end]));
            at = end;
        }
        if at < part.end {
            pieces.push(Piece::new(tone, &self.text[at..part.end]));
        }
        pieces
    }

    fn start(&self, room: usize) -> usize {
        let Some(first) = self.marks.first() else {
            return 0;
        };
        if self.text[..first.end].width() < room {
            return 0;
        }
        // The words before a match say what it is about. They get a third of the line, and
        // more when little follows. The line starts at a word, never at the end of a sentence.
        let (before, rest) = self.text.split_at(first.start);
        let space = (room / 3).max(room.saturating_sub(rest.width() + 1));
        let mut used = 0;
        before
            .split_word_bound_indices()
            .rev()
            .take_while(|(_, word)| {
                used += word.width();
                used <= space
            })
            .filter(|(_, word)| word.contains(char::is_alphanumeric))
            .last()
            .map_or(first.start, |(at, _)| at)
    }
}

/// Prefer whole words on both sides. For a path or a script without
/// spaces the first and last graphemes are the best clues.
fn title_ends(text: &str, width: usize) -> (usize, usize) {
    let edges @ (_, tail) = ends(text, width);
    let before = text[..tail].rfind(' ');
    let after = text[tail..].find(' ').map(|at| tail + at);
    for at in [before, after].into_iter().flatten() {
        let suffix = text[at..].width();
        if suffix < width / 4 || suffix >= width {
            continue;
        }
        let fit = prefix(text, width - 1 - suffix);
        if let Some(space) = text[..fit].rfind(' ')
            && text[..space].width() >= width / 4
        {
            return (space + 1, at);
        }
    }
    edges
}

/// Keep both ends of a long label, with a cell between them for an ellipsis.
pub(crate) fn ends(text: &str, width: usize) -> (usize, usize) {
    let mut left = width.saturating_sub(1);
    let mut tail = text.len();
    for (at, letter) in text.grapheme_indices(true).rev() {
        if left < width / 2 + letter.width() {
            break;
        }
        left -= letter.width();
        tail = at;
    }
    (prefix(text, left), tail)
}

fn prefix(text: &str, width: usize) -> usize {
    let mut used = 0;
    text.grapheme_indices(true)
        .find_map(|(at, letter)| {
            used += letter.width();
            (used > width).then_some(at)
        })
        .unwrap_or(text.len())
}

/// Where each row begins and ends when the words of a text wrap.
fn wrapped(text: &str, width: usize) -> Vec<Range<usize>> {
    let mut rows: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    let mut used = 0;
    for run in text.split_inclusive(char::is_whitespace) {
        let word = at..at + run.trim_end().len();
        at += run.len();
        if word.is_empty() {
            continue;
        }
        let cells = text[word.clone()].width();
        if cells <= width {
            if let Some(row) = rows.last_mut() {
                let more = text[row.end..word.start].width() + cells;
                if used + more <= width {
                    row.end = word.end;
                    used += more;
                    continue;
                }
            }
            rows.push(word);
            used = cells;
            continue;
        }
        // A word that no row can hold starts where the last one ended, and breaks.
        let mut start = rows.pop().map_or(word.start, |row| row.start);
        while let Some(cut) = fits(&text[start..word.end], width) {
            rows.push(start..start + cut);
            let rest = &text[start + cut..word.end];
            start = word.end - rest.trim_start().len();
        }
        used = text[start..word.end].width();
        rows.push(start..word.end);
    }
    rows
}

/// The bytes of a text that fit into `width` cells, or nothing when all of it does. One letter
/// always counts as fitting.
fn fits(text: &str, width: usize) -> Option<usize> {
    let mut used = 0;
    let mut letters = text.grapheme_indices(true);
    let over = letters.find(|(at, letter)| {
        used += letter.width();
        used > width && *at > 0
    });
    over.map(|(at, _)| at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn marked(words: &str) -> Marked {
        let text = "Moved the retry behind the upload lock, so only one of them writes.";
        Marked::default().plain("Chapter 4 of 4. ").searched(
            text,
            Text::Summary,
            &Query::new(words),
            How::Start,
        )
    }

    /// The words of a line, with brackets around the letters that matched.
    fn show(pieces: &[Piece]) -> String {
        let show = |piece: &Piece| match piece {
            Piece::Text { text, tone, .. } if *tone == Tone::Match => format!("[{text}]"),
            Piece::Text { text, .. } => text.clone(),
            _ => String::new(),
        };
        pieces.iter().map(show).collect()
    }

    fn line(words: &str, room: usize) -> String {
        show(&marked(words).pieces(Tone::Dim, room))
    }

    fn rows(words: &str, width: usize) -> Vec<String> {
        let rows = marked(words).rows(Tone::Dim, width, 2);
        rows.iter().map(|(row, _)| show(row)).collect()
    }

    #[test]
    fn two_rows_show_the_match_wherever_it_stands() {
        assert_eq!(
            rows("retry", 47),
            [
                "Chapter 4 of 4. Moved the [retry] behind the",
                "upload lock, so only one of them writes.",
            ]
        );
        assert_eq!(
            rows("lock", 30),
            [
                "Chapter 4 of 4. Moved the",
                "retry behind the upload [lock],…"
            ]
        );
        assert_eq!(
            rows("writes", 30),
            [
                "…retry behind the upload lock,",
                "so only one of them [writes]."
            ]
        );
        assert_eq!(rows("", 30)[0], "Chapter 4 of 4. Moved the");
        assert_eq!(Marked::default().rows(Tone::Dim, 30, 2).len(), 0);
        // The words before a long one keep their row company, and it breaks at the end.
        let long = Marked::default().plain("See src/upload/queue.rs:1184 here");
        let long: Vec<_> = long
            .rows(Tone::Dim, 13, 9)
            .iter()
            .map(|(row, join)| (show(row), *join))
            .collect();
        // Whoever copies these rows gets the path in one piece.
        let row = |text: &str, join| (text.to_owned(), join);
        assert_eq!(
            long,
            [
                row("See src/uplo", Join::Line),
                row("ad/queue.rs:", Join::Word),
                row("1184 here", Join::Word),
            ]
        );
    }

    // [sessions.search] [screen.widths]
    #[test]
    fn searching_for_a_prefix_keeps_the_destination_in_view() {
        let line = Marked::default().searched(
            "Check the upload worker after the retry on production",
            Text::Title,
            &Query::new("prod"),
            How::Start,
        );
        let (_, next) = line.title(Tone::Title, 16, 35);
        let last = show(&next.unwrap().0);
        assert!(last.ends_with("[prod]uction"), "{last}");
    }

    proptest! {
        // [screen.widths] [sessions.search]
        #[test]
        fn titles_stay_inside_both_rows(text in r"[a-z 鍵é👩‍🚀]{1,90}", first in 0usize..50, next in 0usize..70) {
            let marked = Marked::default().searched(&text, Text::Title, &Query::new("a"), How::Start);
            let (top, more) = marked.title(Tone::Title, first, next);
            let more = more.map_or_else(Vec::new, |(more, _)| more);
            for (line, width) in [(top,first),(more,next)] {
                prop_assert!(line.iter().map(Piece::width).sum::<usize>() <= width, "{line:?} {width}");
            }
        }

        #[test]
        fn any_text_wraps_without_losing_a_letter(
            text in r"[a-z \n鍵é👩‍🚀-]{0,90}",
            width in 0_usize..30,
        ) {
            let rows = wrapped(&text, width);
            let shown = rows.iter().map(|row| &text[row.clone()]);
            let letters = |text: &str| text.split_whitespace().collect::<String>();
            prop_assert_eq!(letters(&shown.clone().collect::<Vec<_>>().join(" ")), letters(&text));
            for row in shown {
                let letters = row.graphemes(true).count();
                prop_assert!(letters == 1 || row.width() <= width, "{:?}", row);
            }
        }

        /// Only the number of blanks between two words can change in a copy.
        #[test]
        fn the_rows_of_a_title_give_its_words_back(
            text in r"[a-z./ 鍵é👩‍🚀-]{0,90}",
            width in 3_usize..30,
        ) {
            let mut back = String::new();
            for (row, join) in Marked::default().plain(&text).rows(Tone::Dim, width, 100) {
                back.push_str(if join == Join::Space { " " } else { "" });
                back.push_str(show(&row).trim_end_matches(' '));
            }
            let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
            prop_assert_eq!(words(&back), words(&text));
        }
    }

    #[test]
    fn the_words_before_a_match_take_the_same_cells_when_wrapped() {
        let before = "لا ".repeat(50);
        let mut line = Marked::default().plain(&before).plain("end");
        line.marks.push(before.len()..line.text.len());
        assert_eq!(
            &line.text[line.start(100)..],
            format!("{}end", "لا ".repeat(32))
        );
        let rows = wrapped(&before, 5);
        assert_eq!(rows.len(), 25);
        assert!(rows.into_iter().all(|row| &before[row] == "لا لا"));
    }

    #[test]
    fn a_line_starts_near_the_match_when_that_would_be_cut_off() {
        assert_eq!(
            line("retry lock", 90),
            "Chapter 4 of 4. Moved the [retry] behind the upload [lock], so only one of them writes."
        );
        assert_eq!(
            line("lock", 40),
            "…the upload [lock], so only one of them writes."
        );
        assert_eq!(line("writes", 40), "…lock, so only one of them [writes].");
        // There is no room for words before it.
        assert_eq!(line("lock", 4), "…[lock], so only one of them writes.");
        let moved = "…[Moved] the retry behind the upload lock, so only one of them writes.";
        assert_eq!(line("moved", 8), moved);
        assert_eq!(line("", 4).len(), "Chapter 4 of 4. ".len() + 67);
    }

    #[test]
    fn the_current_chapter_comes_first() {
        let chapter = |session: &str, number| Chapter {
            session: session.into(),
            number,
            title: String::new(),
            summary: String::new(),
            at: 0,
        };
        let all = [
            chapter("a", 2),
            chapter("b", 1),
            chapter("a", 10),
            chapter("a", 1),
        ];
        let chapters = Chapters::of(all.iter());
        let numbers = |id| -> Vec<_> { chapters.get(id).iter().map(|c| c.number).collect() };
        assert_eq!(numbers("a"), [10, 2, 1]);
        assert_eq!(numbers("c"), [0; 0]);
    }
}
