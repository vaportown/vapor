// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep document positions independent of the terminal's 16-bit coordinates.

use crate::document::Document;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span, Text},
    widgets::{Paragraph, Widget, Wrap},
};
use unicode_segmentation::UnicodeSegmentation;

// A paragraph consumes at most one row per grapheme plus the explicit
// line breaks. Preserve ordinary line boundaries and split unusually long
// spans only between graphemes. A single large grapheme stays together.
const CHUNK: usize = 8192;

enum Section<'a> {
    Text(Box<Paragraph<'a>>),
    Indexed(&'a Document, &'a [usize]),
}

pub(crate) struct Wrapped<'a> {
    chunks: Vec<(Section<'a>, usize)>,
    pub(crate) rows: usize,
}

impl<'a> Wrapped<'a> {
    pub(crate) fn new(mut text: Text<'a>, width: u16) -> Self {
        let mut result = Self {
            chunks: Vec::new(),
            rows: 0,
        };
        let mut remaining = CHUNK;
        let mut emit = |part: &mut Text<'a>| {
            if part.lines.is_empty() {
                return;
            }
            let paragraph = Paragraph::new(Text {
                lines: std::mem::take(&mut part.lines),
                ..*part
            })
            .wrap(Wrap { trim: false });
            let rows = paragraph.line_count(width);
            result.rows += rows;
            result
                .chunks
                .push((Section::Text(Box::new(paragraph)), rows));
        };
        // Short labels and messages already fit in a single paragraph.
        if text.lines.len() <= CHUNK
            && text.lines.len()
                + text
                    .lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .map(|span| span.content.len())
                    .sum::<usize>()
                <= CHUNK
        {
            emit(&mut text);
            return result;
        }
        for mut line in std::mem::take(&mut text.lines) {
            let size = 1 + line
                .spans
                .iter()
                .map(|span| span.content.len())
                .sum::<usize>();
            if size > remaining {
                emit(&mut text);
                remaining = CHUNK;
            }
            if size <= CHUNK {
                remaining -= size;
                text.lines.push(line);
                continue;
            }
            let mut room = CHUNK;
            for span in std::mem::take(&mut line.spans) {
                let mut start = 0;
                for (at, _) in span.content.grapheme_indices(true) {
                    if room == 0 {
                        if start < at {
                            line.push_span(Span::styled(
                                span.content[start..at].to_owned(),
                                span.style,
                            ));
                        }
                        start = at;
                        text.lines.push(Line {
                            spans: std::mem::take(&mut line.spans),
                            ..line
                        });
                        emit(&mut text);
                        room = CHUNK;
                    }
                    room -= 1;
                }
                if start == 0 {
                    line.push_span(span);
                } else {
                    line.push_span(Span::styled(span.content[start..].to_owned(), span.style));
                }
            }
            text.lines.push(line);
            emit(&mut text);
        }
        emit(&mut text);
        result
    }

    pub(crate) fn append(&mut self, other: Self) {
        self.rows += other.rows;
        self.chunks.extend(other.chunks);
    }

    pub(crate) fn indexed(&mut self, doc: &'a Document, starts: &'a [usize]) {
        self.rows += starts.len();
        self.chunks
            .push((Section::Indexed(doc, starts), starts.len()));
    }

    pub(crate) fn draw(self, frame: &mut Frame, area: Rect, mut skip: usize) {
        let mut y = area.y;
        for (part, rows) in self.chunks {
            if y >= area.bottom() {
                break;
            }
            if skip >= rows {
                skip -= rows;
                continue;
            }
            let height = (rows - skip).min(usize::from(area.bottom() - y)) as u16;
            let rect = Rect::new(area.x, y, area.width, height);
            let (widget, offset) = match part {
                Section::Text(paragraph) => (*paragraph, skip as u16),
                Section::Indexed(doc, starts) => {
                    let visible = (skip..skip + usize::from(height))
                        .map(|row| doc.row(starts, row))
                        .collect::<Vec<_>>();
                    (Paragraph::new(visible), 0)
                }
            };
            let widget = widget.scroll((offset, 0));
            if rect.bottom().checked_add(offset).is_some() {
                frame.render_widget(widget, rect);
            } else {
                // Paragraph adds the absolute origin before subtracting
                // its scroll. At the last screen coordinate, draw locally.
                let local = Rect::new(0, 0, rect.width, height);
                let mut buffer = Buffer::empty(local);
                widget.render(local, &mut buffer);
                for row in 0..height {
                    for col in 0..rect.width {
                        frame.buffer_mut()[(rect.x + col, y + row)] = buffer[(col, row)].clone();
                    }
                }
            }
            y += height;
            skip = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    #[test]
    fn a_continuous_styled_run_keeps_every_cluster_on_the_last_page() {
        let body = Text::from(Line::from(vec![
            Span::raw("a".repeat(CHUNK - 1)),
            Span::styled("e\u{301}☃", Color::Yellow),
            Span::styled("x".repeat(CHUNK * 8), Color::Green),
            Span::styled("last", Color::Blue),
        ]));
        let page = Wrapped::new(body, 1);
        assert_eq!(page.rows, CHUNK * 9 + 5);
        let mut terminal = Terminal::new(TestBackend::new(1, 4)).unwrap();
        let last = page.rows - 4;
        terminal.draw(|f| page.draw(f, f.area(), last)).unwrap();
        let cells = &terminal.backend().buffer().content;
        assert_eq!(cells.iter().map(|c| c.symbol()).collect::<String>(), "last");
        assert!(cells.iter().all(|c| c.fg == Color::Blue));
    }

    #[test]
    fn a_scrolled_document_can_end_at_the_last_screen_coordinate() {
        let mut terminal = Terminal::new(TestBackend::new(1, u16::MAX)).unwrap();
        terminal
            .draw(|frame| {
                let content = Wrapped::new(Text::from("a\nb\nc"), 1);
                content.draw(frame, Rect::new(0, u16::MAX - 1, 1, 1), 2);
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, u16::MAX - 1)].symbol(), "c");
    }
}
