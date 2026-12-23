// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Small motion. Each one is sent once, and the terminal plays it, so Vapor sleeps while
//! something moves. A terminal that can't play it shows nothing in its place.

use crate::pictures::{Image, transmit};
use crate::theme::Rgb;
use std::f32::consts::TAU;
use std::fmt::Write;

/// How often the terminal plays the frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Times {
    Forever,
    Once,
}

/// Frames, each shown for this many milliseconds.
pub struct Film {
    pub each: u16,
    pub frames: Vec<Image>,
}

/// Sends the frames under this number, and starts them. The picture under them is empty, so
/// a terminal that can't move it shows nothing.
pub fn play(out: &mut String, id: u32, times: Times, film: &Film) {
    let size = film.frames.first().map_or((1, 1), |f| f.size);
    transmit(out, "a=t", &format!("i={id}"), &Image::empty(size));
    for frame in &film.frames {
        transmit(out, "a=f", &format!("i={id},z={}", film.each), frame);
    }
    let times = if times == Times::Forever { 1 } else { 2 };
    let _ = write!(out, "\x1b_Ga=a,i={id},s=3,v={times},q=2\x1b\\");
}

/// One breath of the glow behind a working dot, in milliseconds. About as slow as a person
/// who sits still.
const BREATH: u16 = 2_880;
const STEPS: u16 = 24;

/// A soft glow that swells and fades behind the dot. It covers three cells.
pub fn glow(color: Rgb, cell: (u16, u16)) -> Film {
    // It has no edges, so half the size looks the same and costs a quarter.
    let half = |size: u16| (f32::from(size) / 2.0).max(1.0);
    let size = (
        (half(cell.0) * 3.0).round() as u32,
        half(cell.1).round() as u32,
    );
    let (x0, y0) = (size.0 as f32 / 2.0, size.1 as f32 / 2.0);
    let frame = |step: u16| {
        let swell = 0.5 - 0.5 * (TAU * f32::from(step) / f32::from(STEPS)).cos();
        let reach = y0 * (0.72 + 0.28 * swell);
        Image::paint(size, |x, y| {
            let near = 1.0 - (x - x0).hypot(y - y0) / reach;
            vec![(color, 0.34 * swell * near.max(0.0).powf(0.8))]
        })
    };
    Film {
        each: BREATH / STEPS,
        frames: (0..STEPS).map(frame).collect(),
    }
}

/// How long the ripple of a new session takes, in milliseconds.
pub const RIPPLE: u16 = 440;
const RINGS: u16 = 11;
/// How far it goes, in cells to the left and right.
pub const REACH: u16 = 26;
/// Pixels for each cell of the ripple. It is soft and quick, so few are enough.
const COARSE: (u16, u16) = (2, 4);

/// A ring that leaves the text cursor and fades, over an area of this many cells. `from` is
/// the cell that it starts at. The last frame is empty.
pub fn ripple(color: Rgb, area: (u16, u16), from: (u16, u16)) -> Film {
    let pixels = |cells: u16, each: u16| f32::from(cells) * f32::from(each);
    let size = (
        pixels(area.0, COARSE.0) as u32,
        pixels(area.1, COARSE.1) as u32,
    );
    let start = (
        pixels(from.0, COARSE.0),
        pixels(from.1, COARSE.1) + f32::from(COARSE.1) / 2.0,
    );
    let far = pixels(REACH, COARSE.0);
    let frame = |step: u16| {
        let time = f32::from(step) / f32::from(RINGS);
        // It leaves quickly and slows down.
        let out = far * (1.0 - (1.0 - time).powi(2));
        let thick = 3.0 + 5.0 * time;
        Image::paint(size, |x, y| {
            let off = ((x - start.0).hypot(y - start.1) - out).abs();
            vec![(color, 0.3 * (1.0 - time) * (1.0 - off / thick).max(0.0))]
        })
    };
    Film {
        each: RIPPLE / RINGS,
        frames: (1..=RINGS).map(frame).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strongest(frame: &Image) -> f32 {
        let (width, height) = (i64::from(frame.size.0), i64::from(frame.size.1));
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| frame.solid(x, y))
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_breath_ends_where_it_began() {
        let film = glow(Rgb([0; 3]), (10, 20));
        assert_eq!(film.frames.len(), usize::from(STEPS));
        let strength: Vec<f32> = film.frames.iter().map(strongest).collect();
        assert!(strength[0] < 0.01);
        let peak = strength[usize::from(STEPS) / 2];
        assert!(
            peak > 0.2 && strength.iter().all(|s| *s <= peak),
            "{strength:?}"
        );
        // No step is large enough to be seen as one, also not the one back to the start.
        for (i, now) in strength.iter().enumerate() {
            let next = strength[(i + 1) % strength.len()];
            assert!((now - next).abs() < 0.06, "{strength:?}");
        }
        // It fades out before its edge, so nobody sees a box.
        for frame in &film.frames {
            let (width, height) = (i64::from(frame.size.0), i64::from(frame.size.1));
            for x in 0..width {
                assert!(frame.solid(x, 0).max(frame.solid(x, height - 1)) < 0.09);
            }
        }
    }

    #[test]
    fn a_ripple_is_short_and_leaves_nothing_behind() {
        let film = ripple(Rgb([232, 93, 42]), (60, 14), (20, 1));
        assert!(film.each * film.frames.len() as u16 <= 500);
        assert!(strongest(&film.frames[film.frames.len() - 1]) < 0.01);
        assert!(strongest(&film.frames[0]) > 0.1);
        let mut out = String::new();
        play(&mut out, 7, Times::Once, &film);
        assert!(
            out.ends_with("\x1b_Ga=a,i=7,s=3,v=2,q=2\x1b\\"),
            "plays once"
        );
        assert!(out.len() < 24_000, "{} bytes", out.len());
    }

    #[test]
    fn a_glow_costs_little() {
        let mut out = String::new();
        play(&mut out, 1, Times::Forever, &glow(Rgb([230; 3]), (18, 38)));
        assert!(out.len() < 16_000, "{} bytes", out.len());
    }
}
