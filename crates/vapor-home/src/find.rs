// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The chapters that a search reads, and lines that show which letters it found.

use crate::view::{Piece, Tone};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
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
        let mut at = self.start(room);
        if at > 0 {
            pieces.push(Piece::new(tone, "…"));
        }
        for mark in &self.marks {
            if at < mark.start {
                pieces.push(Piece::new(tone, &self.text[at..mark.start]));
            }
            pieces.push(Piece::new(Tone::Match, &self.text[mark.clone()]));
            at = mark.end;
        }
        if at < self.text.len() {
            pieces.push(Piece::new(tone, &self.text[at..]));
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
        // more when little follows.
        let (before, rest) = self.text.split_at(first.start);
        let space = (room / 3).max(room.saturating_sub(rest.width() + 1));
        before
            .split_word_bound_indices()
            .rev()
            .take_while(|(at, _)| before[*at..].width() <= space)
            .filter(|(_, word)| !word.trim().is_empty())
            .last()
            .map_or(first.start, |(at, _)| at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(words: &str, room: usize) -> String {
        let text = "Moved the retry behind the upload lock, so only one of them writes.";
        let line = Marked::default()
            .plain("Chapter 4 of 4. ")
            .searched(text, Text::Summary, &Query::new(words), How::Start)
            .pieces(Tone::Dim, room);
        let show = |piece: &Piece| match piece {
            Piece::Text { text, tone, .. } if *tone == Tone::Match => format!("[{text}]"),
            Piece::Text { text, .. } => text.clone(),
            _ => String::new(),
        };
        line.iter().map(show).collect()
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
