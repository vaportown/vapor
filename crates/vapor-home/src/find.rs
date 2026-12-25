// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The chapters that a search reads, and lines that show which letters it found.

use crate::view::{CellWidth, Piece, Tone};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use vapor_core::find::{Found, How, Query, Text};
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

    /// Where a session matches, or nothing when it lacks a word.
    pub fn find(&self, query: &Query, session: &Session) -> Option<Found> {
        let chapters = self.get(&session.id).iter();
        let texts = chapters.map(|chapter| (&*chapter.title, &*chapter.summary));
        query.find(&session.title, texts, &session.summary)
    }
}

/// A line of text that knows which of its letters matched.
#[derive(Debug, Default)]
pub struct Marked {
    text: String,
    marks: Vec<Range<usize>>,
}

impl Marked {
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
        let marks = query.marks(text, kind, how).into_iter();
        self.marks
            .extend(marks.map(|mark| from + mark.start..from + mark.end));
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

    /// The line in at most `most` rows. When its first match is further down, they end with the
    /// row that has it.
    pub fn rows(&self, tone: Tone, width: usize, most: usize) -> Vec<Vec<Piece>> {
        // One cell stays free for the sign that words are missing.
        let rows = wrapped(&self.text, width.saturating_sub(1));
        let first = self.marks.first().map_or(0, |mark| mark.start);
        let at = rows.iter().position(|row| first < row.end);
        let from = (at.unwrap_or_default() + 1).saturating_sub(most);
        let to = rows.len().min(from + most);
        let missing = |some: bool| some.then(|| Piece::new(tone, "…"));
        let row = |n: usize| {
            let before = missing(n == from && from > 0);
            let words = self.between(rows[n].clone(), tone);
            let after = missing(n + 1 == to && to < rows.len());
            before.into_iter().chain(words).chain(after).collect()
        };
        (from..to).map(row).collect()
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
        rows.iter().map(|row| show(row)).collect()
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
            .map(|r| show(r))
            .collect();
        assert_eq!(long, ["See src/uplo", "ad/queue.rs:", "1184 here"]);
    }

    proptest! {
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
