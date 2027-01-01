// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Small motion: the sign of whatever works, the ring around a new start, and the light behind
//! words. Words never move or change color.

use crate::pictures::{Image, transmit};
use crate::theme::Rgb;
use std::fmt::Write;
use vapor_proto::home::{Client, Family};

/// Frames, each shown for this many milliseconds.
pub struct Film {
    pub each: u16,
    pub frames: Vec<Image>,
}

impl Film {
    /// How long it plays, in milliseconds.
    pub fn long(&self) -> u64 {
        u64::from(self.each) * self.frames.len() as u64
    }
}

/// Sends the frames under this number, and the terminal plays them once by itself. The picture
/// under them is empty, so a terminal that can't move it shows nothing.
pub fn play(out: &mut String, id: u32, film: &Film) {
    let size = film.frames.first().map_or((1, 1), |f| f.size);
    transmit(out, "a=t", &format!("i={id}"), &Image::empty(size));
    for frame in &film.frames {
        transmit(out, "a=f", &format!("i={id},z={}", film.each), frame);
    }
    let _ = write!(out, "\x1b_Ga=a,i={id},s=3,v=2,q=2\x1b\\");
}

/// Whatever works has this sign, a wisp of vapor that rises by one dot with each step. It always
/// has four dots, so that a row doesn't flicker.
const SIGN: [char; 4] = ['⢣', '⡱', '⡜', '⢎'];
/// How long each step of it stands, in milliseconds.
pub const STEP: u64 = 200;
/// The same while the person works somewhere else.
pub const SLOW: u64 = 1_000;

/// The sign at this step. Each row is a step ahead of the one above it, so that a list never
/// blinks as a whole.
pub fn sign(step: usize, row: u16) -> char {
    SIGN[(step % SIGN.len() + usize::from(row)) % SIGN.len()]
}

/// A client's path through the eight dots is fixed. A model changes how
/// many dots travel together. Recent output alone changes their speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Spinner {
    client: Client,
    dots: u8,
    every: usize,
}

impl Spinner {
    pub fn new(client: Client, family: Option<Family>, output: u64) -> Self {
        use Family::*;
        let dots = match family {
            None | Some(Local | OpenRouter) => 2,
            Some(Sonnet | Terra | Helium | AntigravitySonnet | Mistral) => 3,
            Some(Opus | Sol | Neon | AntigravityOpus | Glm) => 4,
            Some(Fable | Astra | Carbon | DeepSeek | Grok) => 5,
            Some(Kimi) => 6,
        };
        // Output comes in batches. Never infer it from a tool's output,
        // an input token count, or the time spent at the prompt.
        let every = match output {
            0 => 4,
            1..=199 => 2,
            _ => 1,
        };
        Self {
            client,
            dots,
            every,
        }
    }

    pub fn frame(self, step: usize, row: u16) -> char {
        // Clockwise, rising, crossing, and back and forth across the rows.
        let path = match self.client {
            Client::Claude => [0, 3, 4, 5, 7, 6, 2, 1],
            Client::Codex => [6, 2, 1, 0, 7, 5, 4, 3],
            Client::Grok => [0, 3, 6, 1, 4, 7, 2, 5],
            Client::Antigravity => [0, 4, 2, 7, 3, 1, 5, 6],
            Client::OpenCode => [0, 3, 1, 4, 2, 5, 6, 7],
        };
        let at = (step / self.every).wrapping_add(usize::from(row));
        let dots = (0..usize::from(self.dots))
            .fold(0, |bits, n| bits | (1 << path[at.wrapping_add(n) % 8]));
        char::from_u32(0x2800 + dots).unwrap_or('●')
    }
}

/// How strong a light is this many cells behind its front, from 0 to 3. The front is short, and
/// the tail is longer.
fn level(behind: f32) -> usize {
    let share = 1.0 - behind.abs() / if behind > 0.0 { 8.0 } else { 4.0 };
    [0.12, 0.42, 0.72].iter().filter(|&&at| share >= at).count()
}

/// The light behind words about work that goes on. It moves two cells with each step, and the
/// next one follows 13 seconds later. It leans, so that a list never shows it as a stripe.
pub(crate) fn passing(step: usize, (x, y): (u16, u16)) -> usize {
    /// From one light to the next, in cells. A power of two, so that no step is out of line.
    const APART: usize = 128;
    /// The cells that light up before the front comes.
    const AHEAD: usize = 3;
    let at = usize::from(x) + 2 * usize::from(y);
    let behind = step.wrapping_mul(2).wrapping_add(AHEAD).wrapping_sub(at) % APART;
    level(behind as f32 - AHEAD as f32)
}

/// A fresh change can light one place. Only the selected session can own a pass.
/// Deadlines use elapsed time so a delayed frame never catches up by replaying old steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cue {
    Output { start: u64, until: u64 },
    Review(u64),
    Request(u64),
}

impl Cue {
    pub const PASS: u64 = 14 * STEP;
    pub const WIDTH: u16 = 24;

    pub fn active(self, ms: u64) -> bool {
        match self {
            Self::Output { until, .. } => ms < until,
            Self::Review(start) | Self::Request(start) => ms.saturating_sub(start) < 2 * STEP,
        }
    }

    /// One pass. The last frame restores the paper.
    pub fn level(self, ms: u64, cell: u16, width: u16) -> usize {
        if !self.active(ms) {
            return 0;
        }
        let start = match self {
            Self::Output { start, .. } => start,
            Self::Review(start) | Self::Request(start) => {
                return if ms.saturating_sub(start) < STEP {
                    3
                } else {
                    1
                };
            }
        };
        let step = (ms.saturating_sub(start) % Self::PASS / STEP) as f32;
        let front = step / 13.0 * (f32::from(width) + 10.0) - 3.0;
        level(front - f32::from(cell))
    }
}

/// How long the ripple of a new session takes, in milliseconds.
const RIPPLE: u16 = 440;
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

/// A light behind words of this many cells. It is there at once and fades, and the last frame is
/// empty.
pub fn flash(color: Rgb, cells: u16) -> Film {
    const FADES: u16 = 9;
    let size = [cells * COARSE.0, COARSE.1].map(u32::from);
    let frame = |step: u16| {
        let light = 0.4 * f32::from(FADES - step) / f32::from(FADES);
        Image::paint((size[0], size[1]), |_, _| vec![(color, light)])
    };
    Film {
        each: 40,
        frames: (0..=FADES).map(frame).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.live] [screen.fast]
    #[test]
    fn paths_differ_and_only_reported_output_changes_the_pace() {
        let mut paths = std::collections::HashSet::new();
        for client in Client::ALL {
            let draw = |count| Spinner::new(client, None, count);
            let fast = draw(400);
            let path = (0..8).map(|i| fast.frame(i, 0)).collect::<String>();
            assert!(paths.insert(path));
            assert_eq!(draw(0).frame(0, 0), draw(0).frame(3, 0));
            assert_eq!(draw(0).frame(4, 0), fast.frame(1, 0));
            assert_eq!(draw(50).frame(2, 0), fast.frame(1, 0));
            assert_ne!(fast.frame(0, 0), fast.frame(1, 0));
        }
        for family in Family::ALL {
            let spin = Spinner::new(family.client(), Some(family), u64::MAX);
            for step in [0, 1, 2, 8, usize::MAX] {
                let dots = u32::from(spin.frame(step, 10)) - 0x2800;
                assert_eq!(dots.count_ones(), u32::from(spin.dots));
            }
        }
    }

    // [screen.rows]
    #[test]
    fn one_light_crosses_the_screen_and_then_rests() {
        let row = |step, y| (0..100).map(move |x| passing(step, (x, y)));
        let front = |step, y| row(step, y).position(|level| level == 3);
        let mut dark = 0;
        for step in 0..64 {
            // It is one patch of a few cells.
            let lit: Vec<_> = row(step, 0)
                .enumerate()
                .filter(|(_, level)| *level > 0)
                .collect();
            assert!(
                lit.windows(2).all(|pair| pair[1].0 == pair[0].0 + 1),
                "{step}: {lit:?}"
            );
            assert!(lit.len() <= 12, "{step}: {lit:?}");
            if let (Some(now), Some(next)) = (front(step, 0), front(step + 1, 0))
                && now > 0
            {
                assert_eq!(next, now + 2);
                assert_eq!(front(step, 1), Some(now - 2), "it leans");
            }
            dark += usize::from((0..40).all(|x| passing(step, (x, 0)) == 0));
            // The next one is the same, also once the steps start over.
            assert!(row(step, 0).eq(row(step + 64, 0)));
            assert!(row(step, 9).eq(row(step.wrapping_sub(64), 9)));
        }
        assert!(
            dark > 32,
            "words of 40 cells rest for most of the time: {dark}"
        );
    }

    fn strongest(frame: &Image) -> f32 {
        let (width, height) = (i64::from(frame.size.0), i64::from(frame.size.1));
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| frame.solid(x, y))
            .fold(0.0, f32::max)
    }

    #[test]
    fn the_sign_of_what_works_rises_and_always_has_four_dots() {
        // Which side the dot is on, from the upper row to the lower one.
        let sides = |sign: char| {
            let dots = u32::from(sign) - 0x2800;
            [(0, 3), (1, 4), (2, 5), (6, 7)].map(|(left, right)| {
                let on = |dot: u32| dots >> dot & 1 == 1;
                assert_ne!(on(left), on(right), "{sign}");
                on(right)
            })
        };
        for step in 0..8 {
            let [now, next] = [step, step + 1].map(|step| sides(sign(step, 3)));
            assert_eq!(now[1..], next[..3]);
        }
        assert_ne!(sign(0, 0), sign(0, 1), "a list doesn't blink as a whole");
    }

    #[test]
    fn a_ripple_is_short_and_leaves_nothing_behind() {
        let film = ripple(crate::theme::ACCENT, (60, 14), (20, 1));
        assert!(film.each * film.frames.len() as u16 <= 500);
        assert!(strongest(&film.frames[film.frames.len() - 1]) < 0.01);
        assert!(strongest(&film.frames[0]) > 0.1);
        let mut out = String::new();
        play(&mut out, 7, &film);
        assert!(
            out.ends_with("\x1b_Ga=a,i=7,s=3,v=2,q=2\x1b\\"),
            "plays once"
        );
        assert!(out.len() < 24_000, "{} bytes", out.len());
    }

    #[test]
    fn a_flash_is_there_at_once_and_fades() {
        let film = flash(crate::theme::ACCENT, 10);
        let light: Vec<_> = film.frames.iter().map(strongest).collect();
        assert!(light[0] > 0.3 && light[light.len() - 1] < 0.01, "{light:?}");
        assert!(light.windows(2).all(|pair| pair[1] < pair[0]), "{light:?}");
        assert!(film.long() <= 400);
        let mut out = String::new();
        play(&mut out, 7, &film);
        assert!(out.len() < 3_000, "{} bytes", out.len());
    }
}
