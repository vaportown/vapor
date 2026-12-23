// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Usage bars.

use crate::grid::Safe;
use crate::pictures::Picture;
use crate::theme::{Colors, Look, Theme};
use crate::view::Tone;

/// A bar with this little left is drawn as a warning.
const LITTLE: u8 = 10;

/// The bar as a picture.
pub fn picture(left: u8, pace: Option<u8>, width: u16, colors: Colors) -> Picture {
    Picture::Bar {
        cells: width,
        left,
        pace,
        fill: if left <= LITTLE {
            colors.alarm()
        } else {
            colors.shade(0.82)
        },
        rest: colors.shade(0.15),
    }
}

/// The bar as a thin line: heavy for what is left, light for what is used. Each cell shows
/// two halves. Every run of cells has its place, its text, and its look.
pub fn cells(left: u8, pace: Option<u8>, width: u16, theme: &Theme) -> Vec<(u16, Safe, Look)> {
    let halves = |percent: u8| {
        let share = usize::from(percent.min(100)) * usize::from(width) * 2;
        // A little is never nothing, and something used is never drawn as full.
        match share.div_ceil(100) {
            n if n > 0 && percent < 100 && n == usize::from(width) * 2 => n - 1,
            n => n,
        }
    };
    let full = halves(left);
    let fill = if left <= LITTLE {
        Tone::Low
    } else {
        Tone::Text
    };
    let pace = pace
        .map(|p| (halves(p) / 2).min(usize::from(width.saturating_sub(1))))
        .filter(|_| width > 0);
    let (fill, rest) = (theme.look(fill), theme.line());
    let mut out: Vec<(u16, String, Look)> = Vec::new();
    for i in 0..usize::from(width) {
        let half = full.saturating_sub(i * 2);
        let (glyph, look) = match half {
            _ if pace == Some(i) => ('┃', if half > 0 { fill } else { rest }),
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

    fn drawn(left: u8, pace: Option<u8>, width: u16) -> String {
        cells(left, pace, width, &Theme::default())
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect()
    }

    #[test]
    fn a_bar_without_pictures_shows_halves_of_a_cell() {
        assert_eq!(drawn(100, None, 8), "━━━━━━━━");
        assert_eq!(drawn(0, None, 8), "────────");
        assert_eq!(drawn(50, None, 8), "━━━━────");
        assert_eq!(drawn(31, None, 8), "━━╾─────");
        assert_eq!(drawn(1, None, 8), "╾───────", "a little is not nothing");
        assert_eq!(drawn(99, None, 8), "━━━━━━━╾", "nearly full is not full");
        assert_eq!(drawn(62, Some(40), 10), "━━━━┃━╾───");
        assert_eq!(drawn(10, Some(100), 8), "━──────┃");
        assert_eq!(drawn(40, Some(5), 0), "");
    }
}
