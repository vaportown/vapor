// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Usage bars.

use crate::grid::Safe;
use crate::pictures::Picture;
use crate::theme::{Colors, Look, Paint, Paper};
use crate::view::Tone;

/// The bar as a picture. What is left has this tone.
pub fn picture(left: u8, tone: Tone, width: u16, paper: &Paper, colors: Colors) -> Picture {
    let color = |look: Look| match look.ink {
        Some(Paint::Rgb(color)) => color,
        // In the color of the text, it is a little softer than the words beside it.
        _ => colors.shade(0.82),
    };
    Picture::Bar {
        cells: width,
        left,
        fill: color(paper.look(tone)),
        rest: color(paper.line()),
    }
}

/// The bar as a thin line: heavy for what is left, light for what is used. Each cell shows
/// two halves. Every run of cells has its place, its text, and its look.
pub fn cells(left: u8, tone: Tone, width: u16, paper: &Paper) -> Vec<(u16, Safe, Look)> {
    let halves = |percent: u8| {
        let share = usize::from(percent.min(100)) * usize::from(width) * 2;
        // A little is never nothing, and something used is never drawn as full.
        match share.div_ceil(100) {
            n if n > 0 && percent < 100 && n == usize::from(width) * 2 => n - 1,
            n => n,
        }
    };
    let full = halves(left);
    let (fill, rest) = (paper.look(tone), paper.line());
    let mut out: Vec<(u16, String, Look)> = Vec::new();
    for i in 0..usize::from(width) {
        let half = full.saturating_sub(i * 2);
        let (glyph, look) = match half {
            2.. => ('━', fill),
            1 => ('╾', fill),
            0 => ('─', rest),
        };
        match out.last_mut() {
            Some((_, text, last)) if *last == look => text.push(glyph),
            _ => out.push((i as u16, glyph.to_string(), look)),
        }
    }
    out.into_iter()
        .map(|(x, text, look)| (x, Safe::new(&text), look))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn drawn(left: u8, width: u16) -> String {
        cells(left, Tone::Text, width, &Theme::default().paper())
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect()
    }

    #[test]
    fn a_bar_without_pictures_shows_halves_of_a_cell() {
        assert_eq!(drawn(100, 8), "━━━━━━━━");
        assert_eq!(drawn(0, 8), "────────");
        assert_eq!(drawn(50, 8), "━━━━────");
        assert_eq!(drawn(31, 8), "━━╾─────");
        assert_eq!(drawn(1, 8), "╾───────", "a little is not nothing");
        assert_eq!(drawn(99, 8), "━━━━━━━╾", "nearly full is not full");
        assert_eq!(drawn(40, 0), "");
    }
}
