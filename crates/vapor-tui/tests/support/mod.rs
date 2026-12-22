// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Draw one frame off screen and return its text, one line for each row.
use ratatui::{Terminal, backend::TestBackend};
use vapor_tui::{TuiState, ui};

pub fn checkpoint(state: &TuiState, cols: u16, name: &str) -> String {
    surface(cols, name, |frame| ui::draw_frame(frame, state))
}

pub fn surface(cols: u16, name: &str, draw: impl FnOnce(&mut ratatui::Frame<'_>)) -> String {
    sized_surface(cols, 22, name, draw)
}

pub fn sized_surface(
    cols: u16,
    rows: u16,
    _name: &str,
    draw: impl FnOnce(&mut ratatui::Frame<'_>),
) -> String {
    let mut terminal = Terminal::new(TestBackend::new(cols, rows)).unwrap();
    terminal.draw(draw).unwrap();
    let mut text = String::new();
    for row in terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(cols))
    {
        for cell in row {
            text.push_str(cell.symbol());
        }
        text.push('\n');
    }
    text
}
