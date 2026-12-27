// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The panel and the author's preview share the same measurements and painter.
//! An image is always redundant with a reading in the same row.

use crate::{
    columns::Columns,
    layout::{Frame, Region},
    paint::Canvas,
    theme::Theme,
    view::{CellWidth, Line, Piece, Tone, Which, cut},
};
use vapor_proto::views::{Card, Document, Published, Row, Subject, View};

pub(crate) fn measurement(
    row: &Row,
    width: usize,
    above: Option<u32>,
    max: u32,
    bars: bool,
    kept: bool,
) -> Line {
    let key = format!("row/{}", row.id);
    let Some(limit) = above else {
        let mark = if kept { "[x] " } else { "[ ] " };
        return Line::new(
            key,
            vec![
                Piece::new(if kept { Tone::Good } else { Tone::Dim }, mark),
                Piece::new(Tone::Text, cut(&row.label, width.saturating_sub(4))),
            ],
        );
    };
    let tone = if row.current.is_none_or(|n| n > limit) {
        Tone::Caution
    } else {
        Tone::Text
    };
    let reading = |n: Option<u32>| n.map_or_else(|| "missing".to_owned(), |n| n.to_string());
    let current = reading(row.current);
    let both = format!("{} → {current}", reading(row.previous));
    let value = if width >= both.width() + 18 && row.previous.is_some() {
        both
    } else {
        current
    };
    let mut right = vec![Piece::new(tone, &value)];
    let mut space = width.saturating_sub(value.width() + 1);
    if bars
        && space >= 34
        && let Some(n) = row.current
    {
        let cells = 12;
        space -= cells + 1;
        right.push(Piece::new(Tone::Dim, " "));
        right.push(Piece::Bar {
            left: (u64::from(n) * 100 / u64::from(max.max(1))).min(100) as u8,
            cells: cells as u16,
            tone,
        });
    }
    Line::new(key, vec![Piece::new(Tone::Text, cut(&row.label, space))]).right(right)
}

pub(crate) fn compact(card: &Card, width: usize, room: usize) -> Vec<Line> {
    if room < 2 || width < 16 {
        return vec![];
    }
    let kind = if !card.active {
        "Proposal"
    } else if card.offer {
        "View + proposal"
    } else {
        "View"
    };
    let result = if width >= kind.width() + card.result.width() + 14 {
        card.result.clone()
    } else {
        String::new()
    };
    let name = cut(
        &format!("{kind} · {}", card.title),
        width.saturating_sub(result.width() + usize::from(!result.is_empty())),
    );
    let summary_fits = card.finding.width() <= width;
    let mut lines = vec![
        Line::new("title", vec![Piece::new(Tone::Title, name)])
            .right(vec![Piece::new(Tone::Dim, result)]),
        Line::new(
            "summary",
            vec![Piece::new(
                Tone::Changed,
                if summary_fits {
                    card.finding.as_str()
                } else {
                    "Open for details"
                },
            )],
        ),
    ];
    if !summary_fits || room == 2 {
        return lines;
    }
    let count = card.rows.len() + card.remaining;
    let shown = if count > room - 2 { room - 3 } else { room - 2 };
    for (i, row) in card.rows.iter().take(shown).enumerate() {
        lines.push(measurement(
            row,
            width,
            card.above,
            card.max,
            card.bars,
            card.selected.get(i) == Some(&true),
        ));
    }
    if count > shown {
        lines.push(Line::new(
            "more",
            vec![Piece::new(
                Tone::Dim,
                format!("{} more · Open view", count - shown),
            )],
        ));
    }
    lines
}

#[derive(serde::Serialize)]
pub struct Preview {
    pub columns: u16,
    pub rows: u16,
    pub panel_width: u16,
    pub panel_rows: usize,
    pub rows_in_reader: usize,
    pub inline_items: usize,
    pub hidden_items: usize,
    pub bars: usize,
    pub shortened_labels: Vec<String>,
    pub previous_in_detail: Vec<String>,
    pub summary_in_reader: bool,
    pub text: String,
}

/// Show the maximum inline allocation. Occupied space always wins at runtime.
pub fn preview(doc: &Document, columns: u16, rows: u16) -> Preview {
    let grid = Columns::of(columns);
    let (reg, margins) = grid
        .side
        .map_or((Region::Main, grid.main), |side| (Region::Side, side));
    let room = match (reg, rows) {
        (_, 0..=11) => 0,
        (Region::Side, 18..) => 6,
        _ => 2,
    };
    render_preview(doc, columns, rows, margins, reg, room)
}

pub(crate) fn conversation_room(free: usize) -> usize {
    match free {
        0..=1 => 0,
        2..=5 => 2,
        _ => 6,
    }
}

/// Three rows for the session, model and tabs, then the draft and its controls.
/// The actual conversation and a wrapped draft take precedence over the result.
pub fn conversation_preview(doc: &Document, columns: u16, rows: u16) -> Preview {
    let margins = crate::columns::Columns::of(columns).conversation();
    let room = conversation_room(usize::from(rows.saturating_sub(5)));
    render_preview(doc, columns, rows, margins, Region::Main, room)
}

fn render_preview(
    doc: &Document,
    columns: u16,
    rows: u16,
    margins: crate::layout::Margins,
    reg: Region,
    room: usize,
) -> Preview {
    let source = View {
        active: Some(Published {
            revision: 1,
            document: doc.clone(),
            at: 0,
            author: String::new(),
        }),
        prefs: doc.preferences(),
        ..View::default()
    };
    let card = source
        .card(Subject::Session(String::new()))
        .expect("active");
    let lines = compact(&card, margins.width.into(), room);
    let panel_rows = lines.len();
    let mut bars = 0;
    let mut inline_items = 0;
    let mut shortened_labels = Vec::new();
    let mut previous_in_detail = Vec::new();
    for line in &lines {
        if let Some(id) = line.key.strip_prefix("row/") {
            inline_items += 1;
            bars += usize::from(line.right.iter().any(|p| matches!(p, Piece::Bar { .. })));
            let row = card.rows.iter().find(|r| r.id == id).expect("drawn row");
            if !line
                .left
                .iter()
                .any(|p| matches!(p,Piece::Text{text,..} if text==&row.label))
            {
                shortened_labels.push(id.to_string());
            }
            if row.previous.is_some()
                && !line
                    .right
                    .iter()
                    .any(|p| matches!(p,Piece::Text{text,..} if text.contains('→')))
            {
                previous_in_detail.push(id.to_string());
            }
        }
    }
    let mut frame = Frame::empty(columns);
    for (i, line) in lines.into_iter().enumerate() {
        frame.foot(reg, margins, i as u16, (Which::Usage, line));
    }
    let text = if panel_rows > 0 {
        Canvas::new(&frame, panel_rows as u16, &Theme::default())
            .grid
            .text()
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        String::new()
    };
    Preview {
        columns,
        rows,
        panel_width: margins.width,
        panel_rows,
        rows_in_reader: doc.rows.len(),
        inline_items,
        hidden_items: doc.rows.len().saturating_sub(inline_items),
        bars,
        shortened_labels,
        previous_in_detail,
        summary_in_reader: panel_rows == 0 || card.finding.width() > usize::from(margins.width),
        text,
    }
}

#[cfg(test)]
pub(crate) fn proposal(subject: Subject) -> Card {
    let mut view = View::default();
    view.submit(
        "writer",
        vapor_proto::views::Submission {
            base: 0,
            publish: false,
            document: Document {
                version: 1,
                title: "Checklist".into(),
                layout: vapor_proto::views::Layout::Choices,
                result: "Draft 1".into(),
                rows: vec![],
            },
        },
        1,
    )
    .unwrap();
    view.card(subject).unwrap()
}
