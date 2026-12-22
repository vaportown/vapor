// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Finds what a tap hit, and knows which rows have only just come to their place.
//!
//! A question can arrive under a finger that is already on its way down. A row that is new,
//! or that moved, takes no tap for a moment, and Enter can't answer it.

use crate::layout::{Frame, Row, What};
use crate::view::{Tap, Which};

/// How long, in milliseconds, a row must have stood still.
pub const HOLD: u64 = 400;

/// What a tap hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub row: usize,
    pub which: Which,
    pub tap: Tap,
    /// The cell, from the start of the row's `left`.
    pub cell: u16,
}

/// Finds what stands at this cell.
pub fn hit(frame: &Frame, col: u16, row: u16) -> Option<Hit> {
    let narrow = frame.margins.cols <= 50;
    let mut at = usize::from(row);
    // On a narrow pane, the blank row under a line is there for a thumb.
    if narrow && at > 0 && frame.rows.get(at).is_none_or(is_empty) {
        at -= 1;
    }
    let row = frame.rows.get(at)?;
    let reach = if narrow { 2 } else { 0 };
    let tap = row
        .spots
        .iter()
        .filter_map(|spot| {
            let tap = spot.tap.as_ref()?;
            let end = spot.x + spot.width.max(1) - 1;
            let away = spot.x.saturating_sub(col).max(col.saturating_sub(end));
            Some((away, tap))
        })
        .filter(|(away, _)| *away <= reach)
        .min_by_key(|(away, _)| *away)
        .map(|(_, tap)| tap)
        .or(row.tap.as_ref())?;
    Some(Hit {
        row: at,
        which: row.which,
        tap: tap.clone(),
        cell: col.saturating_sub(row.start),
    })
}

fn is_empty(row: &Row) -> bool {
    row.spots.is_empty() && row.tap.is_none()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    /// The item and its row. A question also has its words: the same prompt with another
    /// command in it is a new question.
    id: (Which, String, usize, String),
    since: u64,
    by_daemon: bool,
}

/// When each row on screen came to its place.
#[derive(Debug, Default)]
pub struct Targets(Vec<Seen>);

impl Targets {
    /// Notes a new frame. `by_daemon` says that the person didn't cause it.
    pub fn note(&mut self, frame: &Frame, ms: u64, by_daemon: bool) {
        let mut seen: Vec<Seen> = Vec::with_capacity(frame.rows.len());
        for row in &frame.rows {
            let words = if row.which == Which::Queue {
                words(row)
            } else {
                String::new()
            };
            let nth = seen
                .iter()
                .filter(|s| s.id.0 == row.which && s.id.1 == row.key)
                .count();
            let id = (row.which, row.key.clone(), nth, words);
            let new = match self.0.get(seen.len()) {
                Some(old) if old.id == id => old.clone(),
                _ => Seen {
                    id,
                    since: ms,
                    by_daemon,
                },
            };
            seen.push(new);
        }
        self.0 = seen;
    }

    /// The row has stood still long enough for a tap.
    pub fn settled(&self, row: usize, ms: u64) -> bool {
        self.0.get(row).is_some_and(|s| ms >= s.since + HOLD)
    }

    /// No row of this item came or moved by itself a moment ago, so Enter means it.
    pub fn steady(&self, which: Which, key: &str, ms: u64) -> bool {
        !self
            .0
            .iter()
            .any(|s| s.id.0 == which && s.id.1 == key && s.by_daemon && ms < s.since + HOLD)
    }
}

fn words(row: &Row) -> String {
    row.spots
        .iter()
        .filter_map(|s| match &s.what {
            What::Words(text, _) => Some(text.as_str()),
            What::Bar { .. } | What::Mark(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Scroll, Stack};
    use crate::view::{Line, Piece, Tone};

    fn frame(cols: u16, rows: Vec<Line>) -> Frame {
        Stack {
            parts: vec![(Which::Queue, rows)],
            ..Stack::default()
        }
        .place(cols, 20, &mut Scroll::default())
    }

    fn answers() -> Vec<Line> {
        vec![
            Line::new("n1", vec![Piece::new(Tone::Title, "Rotate the keys")]),
            Line::new(
                "n1",
                vec![
                    Piece::tap(Tone::On, " Allow once ", "once"),
                    Piece::new(Tone::Text, "  "),
                    Piece::tap(Tone::Text, " Reject ", "reject"),
                ],
            ),
            Line::blank(),
            Line {
                tap: Some(Tap("more".into())),
                ..Line::new("more", vec![Piece::new(Tone::Dim, "3 more need you")])
            },
        ]
    }

    #[test]
    fn a_tap_hits_the_word_that_was_drawn_there() {
        let frame = frame(80, answers());
        // Rows: blank, blank, title, answers, blank, more.
        let at = |col, row| hit(&frame, col, row).map(|h| (h.tap.0, h.cell));
        assert_eq!(at(2, 3), Some(("once".into(), 0)), "the padding counts");
        assert_eq!(at(13, 3), Some(("once".into(), 11)));
        assert_eq!(at(14, 3), None, "between two answers");
        assert_eq!(at(16, 3), Some(("reject".into(), 14)));
        assert_eq!(at(5, 2), None, "the title does nothing");
        assert_eq!(at(70, 5), Some(("more".into(), 67)), "the whole row counts");
        assert_eq!(at(5, 6), None);
        assert_eq!(at(5, 40), None);
    }

    #[test]
    fn a_thumb_may_miss_by_a_little_on_a_phone() {
        let frame = frame(40, answers());
        let at = |col, row| hit(&frame, col, row).map(|h| h.tap.0);
        assert_eq!(at(3, 3), Some("once".into()));
        assert_eq!(at(3, 4), Some("once".into()), "the blank row under it");
        assert_eq!(at(30, 6), Some("more".into()), "below the last row");
        assert_eq!(at(26, 3), None, "too far from any answer");
    }

    #[test]
    fn a_row_that_just_came_or_moved_takes_no_tap_and_no_enter() {
        let mut targets = Targets::default();
        targets.note(&frame(80, answers()), 1_000, true);
        assert!(!targets.settled(3, 1_399));
        assert!(!targets.steady(Which::Queue, "n1", 1_399));
        assert!(targets.settled(3, 1_400));
        assert!(targets.steady(Which::Queue, "n1", 1_400));

        // The same frame again changes nothing.
        targets.note(&frame(80, answers()), 5_000, true);
        assert!(targets.settled(3, 5_000));

        // The same prompt asks for something else.
        let mut other = answers();
        other[0].left = vec![Piece::new(Tone::Title, "Delete the keys")];
        targets.note(&frame(80, other), 6_000, true);
        assert!(!targets.steady(Which::Queue, "n1", 6_100));
        assert!(targets.settled(5, 6_100), "the row below didn't move");

        // The person moved it, so Enter follows at once, but a tap still waits.
        let mut lower = answers();
        lower.insert(0, Line::new("n0", vec![Piece::new(Tone::Title, "Name it")]));
        targets.note(&frame(80, lower), 9_000, false);
        assert!(targets.steady(Which::Queue, "n1", 9_001));
        assert!(!targets.settled(3, 9_001));
    }
}
