// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Draws a frame: the cells, the pictures, and the text cursor.

use crate::grid::{Grid, Safe};
use crate::layout::{Frame, What};
use crate::theme::Theme;
use crate::view::Tone;
use std::fmt::Write;

/// Everything on screen, before it becomes bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canvas {
    pub grid: Grid,
    pub cursor: Option<(u16, u16)>,
}

impl Canvas {
    pub fn new(frame: &Frame, rows: u16, theme: &Theme) -> Self {
        let cols = frame.margins.cols;
        let mut grid = Grid::new(cols, rows);
        let main = frame.main();
        let mut cursor = None;
        for (i, row) in frame.rows.iter().enumerate() {
            let y = i as u16;
            let mark = if main == Some(i) {
                cursor = row.cursor.map(|x| (x, y));
                Some(('▎', theme.mark()))
            } else if row.marked {
                Some(('▸', theme.look(Tone::Text)))
            } else {
                row.edge.map(|c| (c, theme.line()))
            };
            if let Some((c, look)) = mark {
                grid.put(frame.margins.mark(), y, &Safe::new(&c.to_string()), look);
            }
            for spot in &row.spots {
                match &spot.what {
                    What::Words(text, tone) => grid.put(spot.x, y, text, theme.look(*tone)),
                    What::Bar { left, pace } => {
                        for (x, text, look) in crate::bar::cells(*left, *pace, spot.width, theme) {
                            grid.put(spot.x + x, y, &text, look);
                        }
                    }
                    What::Mark(_) => {}
                }
            }
        }
        Self { grid, cursor }
    }
}

/// Knows what the terminal shows, and sends only what differs.
#[derive(Debug)]
pub struct Painter {
    pub theme: Theme,
    shown: Option<Canvas>,
    size: (u16, u16),
}

impl Painter {
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            shown: None,
            size: (0, 0),
        }
    }

    /// Something else drew on the terminal, so the next frame starts from an empty screen.
    pub fn forget(&mut self) {
        self.shown = None;
    }

    /// The bytes that turn what the terminal shows into this frame. There are none when
    /// nothing changed.
    pub fn draw(&mut self, frame: &Frame, rows: u16) -> String {
        let size = (frame.margins.cols, rows);
        let new = Canvas::new(frame, rows, &self.theme);
        let mut out = String::new();
        let old = self
            .shown
            .take()
            .filter(|_| self.size == size)
            .unwrap_or_else(|| {
                out.push_str("\x1b[0m\x1b[2J\x1b[?25l");
                Canvas {
                    grid: Grid::new(size.0, size.1),
                    cursor: None,
                }
            });
        new.grid.changes(&old.grid, &mut out);
        match (old.cursor, new.cursor) {
            (Some(_), None) => out.push_str("\x1b[?25l"),
            // Every write moves the cursor, so it goes back after each of them.
            (before, Some((x, y))) if before != new.cursor || !out.is_empty() => {
                let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
                if before.is_none() {
                    out.push_str("\x1b[?25h");
                }
            }
            _ => {}
        }
        self.shown = Some(new);
        self.size = size;
        if out.is_empty() {
            return out;
        }
        // The terminal shows everything between these two at once.
        format!("\x1b[?2026h{out}\x1b[?2026l")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Scroll, Stack};
    use crate::theme::{Colors, Depth, Rgb};
    use crate::view::{Line, Piece, Which};

    fn theme() -> Theme {
        Theme {
            colors: Some(Colors {
                ink: Rgb([20; 3]),
                paper: Rgb([255; 3]),
            }),
            depth: Depth::Full,
        }
    }

    fn frame(prompt: &str, focused: bool) -> Frame {
        let field = Line {
            marked: focused,
            cursor: focused.then_some(3),
            ..Line::new("prompt", vec![Piece::new(Tone::Text, prompt)])
        };
        let row = Line {
            marked: !focused,
            ..Line::new("s", vec![Piece::new(Tone::Title, "9 working")])
        };
        Stack {
            head: vec![field],
            parts: vec![(Which::Sessions, vec![row])],
            ..Stack::default()
        }
        .place(30, 6, &mut Scroll::default())
    }

    #[test]
    fn a_letter_costs_a_few_bytes_and_nothing_costs_none() {
        let mut painter = Painter::new(theme());
        let first = painter.draw(&frame("Fix", true), 6);
        assert!(first.contains("\x1b[2J"));
        assert_eq!(painter.draw(&frame("Fix", true), 6), "");
        let next = painter.draw(&frame("Fixe", true), 6);
        assert_eq!(next, "\x1b[?2026h\x1b[2;6He\x1b[2;6H\x1b[?2026l");
    }

    #[test]
    fn the_orange_mark_follows_the_highlight() {
        let canvas = |focused| Canvas::new(&frame("Fix", focused), 6, &theme());
        assert_eq!(canvas(true).grid.text(), "\n▎ Fix\n\n  9 working\n\n\n");
        assert_eq!(canvas(true).cursor, Some((5, 1)));
        assert_eq!(canvas(false).grid.text(), "\n  Fix\n\n▎ 9 working\n\n\n");
        assert_eq!(canvas(false).cursor, None);
        // A field with the text cursor has the orange mark, and the row it aims at has `▸`.
        let mut both = frame("Fix", true);
        both.rows[3].marked = true;
        let both = Canvas::new(&both, 6, &theme()).grid.text();
        assert_eq!(both, "\n▎ Fix\n\n▸ 9 working\n\n\n");
    }

    #[test]
    fn a_new_size_starts_over() {
        let mut painter = Painter::new(theme());
        painter.draw(&frame("Fix", true), 6);
        assert!(painter.draw(&frame("Fix", true), 7).contains("\x1b[2J"));
        assert!(!painter.draw(&frame("Fix", true), 7).contains("\x1b[2J"));
        painter.forget();
        assert!(painter.draw(&frame("Fix", true), 7).contains("\x1b[2J"));
    }
}
