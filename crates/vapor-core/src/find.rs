// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Finds sessions by the words in their titles and chapters.
//!
//! The screen searches the open sessions after every key, and the daemon searches the closed
//! ones, both by this rule. Blood builds reuse one scratch buffer across pages.
#[cfg(feature = "blood")]
mod batch;
#[cfg(feature = "blood")]
mod cache;

use std::iter::once;
use std::ops::Range;

/// The most closed sessions that one search returns.
pub const CLOSED: usize = 50;
/// For longer pastes, skip repeated words before building more lookup tables.
const WORDS: usize = 32;
/// As many letters as there are bits to follow them with.
const LETTERS: usize = 64;

/// What the person typed. A session has to hold every word, in any order and place.
#[derive(Debug, Clone, Default)]
pub struct Query(Vec<Word>, #[cfg(feature = "blood")] batch::Prepared);

/// [sessions.search] A single active filter may reuse normalized session text.
/// Each query computes its own hits. Drop the cache when the filter closes.
#[derive(Default)]
pub struct SearchCache {
    #[cfg(feature = "blood")]
    rows: Option<cache::Rows>,
}

impl std::fmt::Debug for SearchCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchCache").finish_non_exhaustive()
    }
}

impl SearchCache {
    pub fn find_many<'a, C>(
        &mut self,
        query: &Query,
        rows: impl Iterator<Item = (&'a str, C, &'a str)> + Clone,
    ) -> Vec<Option<Found>>
    where
        C: Iterator<Item = (&'a str, &'a str)> + Clone,
    {
        #[cfg(feature = "blood")]
        {
            if !query.is_empty()
                && let Some(found) = self.search(query, rows.clone())
            {
                return found;
            }
            self.rows = None;
        }
        query.find_many(rows)
    }
}

/// Where and how a session matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    /// The line that matched. A session is as good as the word that fits it worst, and this
    /// is where that word stands.
    pub at: At,
    pub how: How,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum At {
    Title,
    /// Counted back from the current chapter, which is 0.
    Chapter(usize),
    /// What the session did last.
    Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum How {
    /// The letters stand together, from the start of a word.
    Start,
    /// They stand together inside a word.
    Middle,
    /// They stand apart, in their order. The first one starts a word.
    Apart,
}

/// In a title, the letters of a word may stand apart over several words, so `fxrc` finds
/// `Fix the race`. In a summary that would find nearly everything, so there they have to
/// stand in one word, and there have to be enough of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Text {
    Title,
    Summary,
}

impl Found {
    /// The smallest is the best. Of two equal ones, the newer session comes first.
    ///
    /// Letters together beat letters apart. After that comes the place: the title, the
    /// current chapter, what the session did last, and then the older chapters.
    pub const fn rank(&self) -> (bool, u8, bool) {
        let place = match self.at {
            At::Title => 0,
            At::Chapter(0) => 1,
            At::Summary => 2,
            At::Chapter(_) => 3,
        };
        (
            matches!(self.how, How::Apart),
            place,
            matches!(self.how, How::Middle),
        )
    }
}

impl Query {
    pub fn new(text: &str) -> Self {
        let mut words = text.split_whitespace();
        let mut query: Vec<_> = words.by_ref().take(WORDS).map(Word::new).collect();
        if query.len() == WORDS {
            let mut seen: std::collections::HashSet<_> =
                text.split_whitespace().take(WORDS).collect();
            query.extend(words.filter(|word| seen.insert(*word)).map(Word::new));
        }
        #[cfg(feature = "blood")]
        let compiled = batch::Prepared::new(&query);
        Self(
            query,
            #[cfg(feature = "blood")]
            compiled,
        )
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Where a session matches, or nothing when it lacks a word. `chapters` gives their
    /// titles and summaries, the current one first. `summary` says what the session did last.
    pub fn find<'a>(
        &self,
        title: &str,
        chapters: impl Iterator<Item = (&'a str, &'a str)> + Clone,
        summary: &str,
    ) -> Option<Found> {
        #[cfg(feature = "blood")]
        if let Some(found) = self.1.search(once((title, chapters.clone(), summary))) {
            return found[0];
        }
        self.reference(title, chapters, summary)
    }

    /// One result per input session. Consume the entire page or use the source
    /// implementation if the foreign call refused any part of the input.
    pub fn find_many<'a, C>(
        &self,
        rows: impl Iterator<Item = (&'a str, C, &'a str)> + Clone,
    ) -> Vec<Option<Found>>
    where
        C: Iterator<Item = (&'a str, &'a str)> + Clone,
    {
        if self.is_empty() {
            return rows
                .map(|_| {
                    Some(Found {
                        at: At::Title,
                        how: How::Start,
                    })
                })
                .collect();
        }
        #[cfg(feature = "blood")]
        {
            if let Some(hits) = self.1.current(rows.clone()) {
                return hits;
            }
            if let Some(found) = self.1.search(rows.clone()) {
                return found;
            }
        }
        rows.map(|(title, chapters, summary)| self.reference(title, chapters, summary))
            .collect()
    }

    fn reference<'a>(
        &self,
        title: &str,
        chapters: impl Iterator<Item = (&'a str, &'a str)> + Clone,
        summary: &str,
    ) -> Option<Found> {
        let mut worst = Found {
            at: At::Title,
            how: How::Start,
        };
        for word in &self.0 {
            let found = word.find(title, chapters.clone(), summary)?;
            // Of two words that only older chapters hold, the chapter that goes further back
            // is more likely to hold both.
            if (found.rank(), found.at) > (worst.rank(), worst.at) {
                worst = found;
            }
        }
        Some(worst)
    }

    /// The bytes of a text to highlight, from left to right. Letters that stand apart are
    /// left out, unless the session matched that way.
    pub fn marks(&self, text: &str, kind: Text, how: How) -> Vec<Range<usize>> {
        #[cfg(feature = "blood")]
        if let Some(marks) = self.1.marks(text, kind, how) {
            return marks;
        }
        self.reference_marks(text, kind, how)
    }

    fn reference_marks(&self, text: &str, kind: Text, how: How) -> Vec<Range<usize>> {
        let mut marks: Vec<_> = self
            .0
            .iter()
            .flat_map(|word| word.marks(text, kind, how == How::Apart))
            .collect();
        marks.sort_by_key(|mark| mark.start);
        marks.dedup_by(|next, last| {
            let touch = next.start <= last.end;
            if touch {
                last.end = last.end.max(next.end);
            }
            touch
        });
        marks
    }
}

/// One word that the person typed.
#[derive(Debug, Clone)]
struct Word {
    letters: Vec<char>,
    /// An identifier longer than the bit mask must match in full, with its letters together.
    tail: Vec<char>,
    /// For each ASCII letter of a text, the places in this word where it fits, one bit each.
    fits: [u64; 128],
}

fn lower(letter: char) -> char {
    letter.to_lowercase().next().unwrap_or(letter)
}

impl Word {
    fn new(word: &str) -> Self {
        let mut chars = word.chars().map(lower);
        let letters: Vec<_> = chars.by_ref().take(LETTERS).collect();
        let tail = chars.collect();
        let mut fits = [0; 128];
        for (letter, fits) in (0_u8..).map(char::from).zip(&mut fits) {
            *fits = places(&letters, letter);
        }
        Self {
            letters,
            tail,
            fits,
        }
    }

    /// The places in this word where a letter fits.
    fn fits(&self, letter: char) -> u64 {
        match self.fits.get(letter as usize) {
            Some(places) => *places,
            None => places(&self.letters, letter),
        }
    }

    /// The bit of the last letter.
    fn whole(&self) -> u64 {
        1 << (self.letters.len() - 1)
    }

    fn may_stand_apart(&self, kind: Text) -> bool {
        kind == Text::Title || self.letters.len() >= 4
    }

    fn find<'a>(
        &self,
        title: &str,
        chapters: impl Iterator<Item = (&'a str, &'a str)>,
        summary: &str,
    ) -> Option<Found> {
        let lines = |(n, (title, summary))| {
            let at = At::Chapter(n);
            [(at, Text::Title, title), (at, Text::Summary, summary)]
        };
        let mut chapters = chapters.enumerate();
        let now = chapters.next();
        let texts = once((At::Title, Text::Title, title))
            .chain(now.into_iter().flat_map(lines))
            .chain(once((At::Summary, Text::Summary, summary)))
            .chain(chapters.flat_map(lines));

        let mut best: Option<Found> = None;
        for (at, kind, text) in texts {
            // The places come from the best to the worst.
            let how = How::Start;
            if best.is_some_and(|best| best.rank() <= Found { at, how }.rank()) {
                break;
            }
            if let Some(how) = self.look(text, kind) {
                let found = Found { at, how };
                if best.is_none_or(|best| found.rank() < best.rank()) {
                    best = Some(found);
                }
            }
        }
        best
    }

    fn look(&self, text: &str, kind: Text) -> Option<How> {
        if !self.tail.is_empty() {
            return self.long_match(text).map(|(how, _)| how);
        }
        let whole = self.whole();
        let (mut walk, mut inside, mut apart) = (Walk::default(), 0, 0);
        for letter in text.chars() {
            apart |= walk.step(self, letter, kind);
            inside |= walk.inside;
            if walk.start & whole != 0 {
                return Some(How::Start);
            }
        }
        if inside & whole != 0 {
            Some(How::Middle)
        } else if apart & whole != 0 && self.may_stand_apart(kind) {
            Some(How::Apart)
        } else {
            None
        }
    }

    /// Check the rest only where the prefix matched. A later match at the
    /// start of a word beats one in the middle.
    fn long_match(&self, text: &str) -> Option<(How, Range<usize>)> {
        if text.len() < LETTERS + self.tail.len() {
            return None;
        }
        let mut walk = Walk::default();
        let mut chars = text.chars();
        let mut middle = None;
        let whole = self.whole();
        while let Some(letter) = chars.next() {
            walk.step(self, letter, Text::Title);
            if walk.inside & whole == 0 || (middle.is_some() && walk.start & whole == 0) {
                continue;
            }
            let mut rest = chars.clone();
            if !self.tail.iter().all(|c| rest.next().map(lower) == Some(*c)) {
                continue;
            }
            let prefix_end = text.len() - chars.as_str().len();
            let start = text[..prefix_end].char_indices().rev().nth(LETTERS - 1)?.0;
            let range = start..text.len() - rest.as_str().len();
            if walk.start & whole != 0 {
                return Some((How::Start, range));
            }
            middle = Some((How::Middle, range));
        }
        middle
    }

    /// The bytes that [`Self::look`] found. It is asked only for lines that are shown.
    fn marks(&self, text: &str, kind: Text, apart: bool) -> Vec<Range<usize>> {
        if !self.tail.is_empty() {
            return self
                .long_match(text)
                .map(|(_, range)| range)
                .into_iter()
                .collect();
        }
        let whole = self.whole();
        let (mut walk, mut inside) = (Walk::default(), None);
        let mut letters = Vec::new();
        for (at, letter) in text.char_indices() {
            let could_be = walk.step(self, letter, kind);
            letters.push((at..at + letter.len_utf8(), could_be));
            if walk.inside & whole != 0 {
                inside.get_or_insert(letters.len());
            }
            if walk.start & whole != 0 {
                inside = Some(letters.len());
                break;
            }
        }
        let mut marks = Vec::new();
        if let Some(end) = inside {
            let from = end - self.letters.len();
            marks.push(letters[from].0.start..letters[end - 1].0.end);
            return marks;
        }
        if !apart || !self.may_stand_apart(kind) {
            return marks;
        }
        // Back from the letter that completed the word.
        let mut want = whole;
        let end = letters
            .iter()
            .position(|(_, could_be)| could_be & want != 0);
        for (at, could_be) in letters[..end.map_or(0, |end| end + 1)].iter().rev() {
            if could_be & want != 0 {
                marks.push(at.clone());
                want >>= 1;
            }
        }
        marks
    }
}

fn places(word: &[char], letter: char) -> u64 {
    let letter = lower(letter);
    let fits = word.iter().enumerate().filter(|(_, l)| **l == letter);
    fits.fold(0, |all, (place, _)| all | (1 << place))
}

/// How far each kind of match has come in a text. Bit 4 is set when the first five letters
/// of the word are found.
#[derive(Debug, Clone, Copy, Default)]
struct Walk {
    /// Letters together that began at the start of a word, up to the letter at hand.
    start: u64,
    /// Letters together that began anywhere, up to the letter at hand.
    inside: u64,
    /// Letters apart, in this word of the text.
    here: u64,
    /// Letters apart, in the whole text so far.
    so_far: u64,
    last: char,
}

impl Walk {
    /// Takes the next letter of the text. Returns the places in the word that it can take
    /// when the letters stand apart.
    fn step(&mut self, word: &Word, letter: char, kind: Text) -> u64 {
        #[cfg(test)]
        tests::LOOKED.with(|looked| looked.set(looked.get() + 1));
        let fits = word.fits(letter);
        let starts =
            !self.last.is_alphanumeric() || (self.last.is_lowercase() && letter.is_uppercase());
        self.last = letter;
        self.start = ((self.start << 1) | u64::from(starts)) & fits;
        self.inside = ((self.inside << 1) | 1) & fits;
        let next = match (starts, kind) {
            (false, _) => self.here << 1,
            (true, Text::Title) => (self.so_far << 1) | 1,
            (true, Text::Summary) => 1,
        };
        if starts {
            self.here = 0;
        }
        self.here |= next & fits;
        self.so_far |= next & fits;
        next & fits
    }
}

#[test]
fn a_pasted_identifier_matches_and_marks_every_letter() {
    let prefix = "a".repeat(299);
    let query = Query::new(&format!("{prefix}É"));
    let other = format!("{prefix}b");
    assert_eq!(query.find(&other, std::iter::empty(), ""), None);
    assert!(query.marks(&other, Text::Title, How::Apart).is_empty());

    let full = format!("{prefix}é");
    let summary = format!("x{full} {full}");
    let hit = query
        .find(&other, once(("", summary.as_str())), "")
        .unwrap();
    assert_eq!(
        hit,
        Found {
            at: At::Chapter(0),
            how: How::Start
        }
    );
    let marks = query.marks(&summary, Text::Summary, hit.how);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0], summary.len() - full.len()..summary.len());
}

#[test]
fn every_word_counts_even_after_a_long_paste() {
    let query = Query::new(&format!("{}lock", "fix ".repeat(WORDS)));
    assert!(query.find("Fix", std::iter::empty(), "").is_none());
    assert!(query.find("Fix", std::iter::empty(), "Lock").is_some());
}

#[cfg(test)]
#[path = "find_tests.rs"]
mod tests;
