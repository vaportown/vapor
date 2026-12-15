// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Render each frame once. Ordinary tests inspect cells without constructing an SVG.
use ratatui::{
    Terminal,
    backend::TestBackend,
    style::{Color, Modifier},
};
use std::{collections::BTreeSet, fmt::Write, sync::OnceLock};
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
    name: &str,
    draw: impl FnOnce(&mut ratatui::Frame<'_>),
) -> String {
    static MAPPED: OnceLock<BTreeSet<String>> = OnceLock::new();
    let names = MAPPED.get_or_init(|| {
        let map: serde_json::Value =
            serde_json::from_str(include_str!("../../../../vlint.journeys.json")).unwrap();
        map["journeys"]
            .as_object()
            .unwrap()
            .values()
            .filter(|goal| goal["run"][0] == "cargo")
            .flat_map(|goal| goal["steps"].as_array().unwrap())
            .filter_map(|step| step["image"].as_str().map(str::to_owned))
            .collect()
    });
    assert!(
        names.contains(name),
        "Add {name} to a terminal step in vlint.journeys.json"
    );
    let mut terminal = Terminal::new(TestBackend::new(cols, rows)).unwrap();
    terminal.draw(draw).unwrap();
    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    for row in buffer.content.chunks(usize::from(cols)) {
        for cell in row {
            text.push_str(cell.symbol());
        }
        text.push('\n');
    }
    let Some(dir) = ["VLINT_WALK_DIR", "RA_WALK_DIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|path| !path.is_empty())
    else {
        return text;
    };
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}"><rect width="100%" height="100%" fill="#101010"/><g font-family="monospace" font-size="14">"##,
        u32::from(cols) * 9,
        u32::from(rows) * 18
    );
    let rgb = |c: Color, default: &str| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::DarkGray => "#606060".into(),
        _ => default.to_owned(),
    };
    // Paint all backgrounds first so the second cell of a wide glyph cannot hide its ink.
    let mut ink = String::new();
    for y in 0..rows {
        for x in 0..cols {
            let cell = &buffer[(x, y)];
            let mut fg = rgb(cell.fg, "#f2f2f0");
            let mut bg = rgb(cell.bg, "#101010");
            if cell.modifier.contains(Modifier::REVERSED) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let _ = write!(
                svg,
                r#"<rect x="{}" y="{}" width="9" height="18" fill="{bg}"/>"#,
                x * 9,
                y * 18
            );
            if cell.symbol() == " " {
                continue;
            }
            let glyph = cell
                .symbol()
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let _ = write!(
                ink,
                r#"<text x="{}" y="{}" fill="{fg}""#,
                x * 9,
                y * 18 + 14
            );
            for (flag, attr) in [
                (Modifier::BOLD, r#" font-weight="bold""#),
                (Modifier::DIM, r#" opacity="0.6""#),
                (Modifier::UNDERLINED, r#" text-decoration="underline""#),
            ] {
                if cell.modifier.contains(flag) {
                    ink.push_str(attr);
                }
            }
            let _ = write!(ink, ">{glyph}</text>");
        }
    }
    svg.push_str(&ink);
    svg.push_str("</g></svg>");
    std::fs::write(std::path::Path::new(&dir).join(name), svg).unwrap();
    text
}
