// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use pulldown_cmark::Alignment;

#[derive(Default)]
pub(super) struct Table {
    pub align: Vec<Alignment>,
    rows: Vec<Vec<Runs>>,
    cells: Vec<Runs>,
}

impl Table {
    pub fn cell(&mut self, cell: Runs) {
        self.cells.push(cell);
    }

    pub fn end_row(&mut self) {
        self.rows.push(std::mem::take(&mut self.cells));
    }

    pub fn lines(self, width: usize, tone: Tone, compact: bool) -> Vec<Line> {
        let mut sizes = vec![0; self.align.len()];
        for row in &self.rows {
            for (size, cell) in sizes.iter_mut().zip(row) {
                *size = (*size).max(cell.text.width());
            }
        }
        let gap = sizes.len().saturating_sub(1) * 3;
        if gap + sizes.iter().sum::<usize>() > width {
            return self.stacked(width, tone);
        }
        let mut lines = Vec::new();
        for row in self.rows {
            let mut pieces = Vec::new();
            for (col, cell) in row.into_iter().enumerate() {
                if col != 0 {
                    pieces.push(Piece::new(Tone::Dim, if compact { "   " } else { " │ " }));
                }
                let content = cell.wrap(tone, width, 0).pop().unwrap_or_default();
                let used: usize = content.left.iter().map(Piece::width).sum();
                let extra = if compact {
                    0
                } else {
                    sizes[col].saturating_sub(used)
                };
                let before = match self.align[col] {
                    Alignment::Right => extra,
                    Alignment::Center => extra / 2,
                    _ => 0,
                };
                if before > 0 {
                    pieces.push(Piece::new(tone, " ".repeat(before)));
                }
                pieces.extend(content.left);
                if col + 1 < sizes.len() && extra > before {
                    pieces.push(Piece::new(tone, " ".repeat(extra - before)));
                }
            }
            lines.push(Line::new("", pieces));
        }
        lines
    }

    /// Once a cell needs several rows, keep those rows together. Selecting
    /// a long path should never pick up a value from the next column.
    fn stacked(self, width: usize, tone: Tone) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut rows = self.rows.into_iter();
        let Some(header) = rows.next() else {
            return lines;
        };
        let labels = header
            .iter()
            .map(|cell| cell.text.width())
            .max()
            .unwrap_or(0);
        let repeat = header.len() > 1
            && rows.len() > 0
            && labels <= 18
            && labels + 10 <= width
            && header
                .iter()
                .all(|cell| !cell.text.is_empty() && !cell.has_link());
        if !repeat {
            for cell in &header {
                lines.extend(cell.wrap(tone, width, 0));
            }
        }
        for row in rows {
            if header.len() > 1 && !lines.is_empty() {
                lines.push(Line::blank());
            }
            for (cell, title) in row.into_iter().zip(&header) {
                if !repeat {
                    lines.extend(cell.wrap(tone, width, 0));
                    continue;
                }
                let mut label = title.wrap(tone, width, 0).pop().unwrap_or_default().left;
                label.push(Piece::new(
                    tone,
                    " ".repeat(labels + 2 - title.text.width()),
                ));
                for mut line in cell.wrap(tone, width - labels - 2, 0) {
                    line.label = label.len();
                    line.left.splice(0..0, std::mem::take(&mut label));
                    lines.push(line);
                    label.push(Piece::new(tone, " ".repeat(labels + 2)));
                }
            }
        }
        lines
    }
}
