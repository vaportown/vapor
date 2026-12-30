// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [work.request] Read-only lines in the detail that owns the work.
//! Keep the order of the feed. Nothing here adds an action or a request.

use crate::view::{CellWidth, Join, Tone, cut, flow};
use vapor_proto::{
    home::WorkStatus,
    work::{Card, Subject},
};

/// [work.request] No prior action or status is current during a failed read.
pub(crate) fn unavailable(
    status: &WorkStatus,
    owner: &Subject,
) -> Option<Vec<(Tone, String, Join)>> {
    let WorkStatus::Unavailable(previous) = status else {
        return None;
    };
    let mut rows = vec![(Tone::Title, "Work unavailable".into(), Join::Line)];
    for (_, id) in previous.iter().filter(|(subject, _)| subject == owner) {
        rows.push((Tone::Dim, format!("Last seen · #{id}"), Join::Line));
    }
    Some(rows)
}

fn fields(card: &Card) -> [(Tone, String); 3] {
    let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = format!("Request #{} · {}", card.id, line(&card.title));
    let status = line(&crate::markdown::plain(&card.status));
    let mut next = line(&crate::markdown::plain(&card.next));
    if !next.is_empty() {
        next.insert_str(0, "Next · ");
    }
    [
        (Tone::Title, title),
        (Tone::Text, status),
        (Tone::Text, next),
    ]
}

/// The latest answer shares its space with at most three lines of work.
pub(crate) fn summary(cards: &[Card], width: usize, tab: &str) -> Vec<(Tone, String, Join)> {
    let Some(card) = cards.first() else {
        return Vec::new();
    };
    let mut rows = fields(card);
    if cards.len() > 1 || rows.iter().any(|(_, text)| text.width() > width) {
        let more = format!(" · More in {tab}");
        rows[0].1 = cut(&rows[0].1, width.saturating_sub(more.width())) + &more;
    }
    rows.into_iter()
        .filter(|(_, text)| !text.is_empty())
        .map(|(tone, text)| (tone, cut(&text, width), Join::Line))
        .collect()
}

/// Mission details and session activity can scroll through all the work.
pub(crate) fn details<'a>(
    cards: impl IntoIterator<Item = &'a Card>,
    width: usize,
) -> Vec<(Tone, String, Join)> {
    let mut rows = Vec::new();
    for card in cards {
        for (tone, text) in fields(card) {
            let text = flow(&text, width, 0).into_iter();
            rows.extend(text.map(|(row, join)| (tone, row, join)));
        }
    }
    rows
}
