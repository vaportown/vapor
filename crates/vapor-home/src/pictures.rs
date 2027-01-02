// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pictures through the Kitty graphics protocol: the round ends of a pill, usage bars, and the
//! marks of Vapor and of the clients.
//!
//! A picture lies under the text and never says something that the text doesn't. It is drawn
//! at the terminal's own cell size, sent once, and after that only moved.

use crate::curve::Slice;
use crate::theme::{Colors, Rgb};
use crate::view::Mark;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::fmt::Write;
use vapor_proto::home::Client;

mod preview;
pub use preview::Preview;

/// What a picture shows. Equal ones have the same pixels, so one of them serves every row.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Picture {
    /// A decision image, fitted to the visible cells of its panel.
    Preview {
        preview: Preview,
        cells: u16,
        rows: u16,
    },
    /// The round end of a pill.
    Cap {
        right: bool,
        color: Rgb,
    },
    /// A usage bar with this percentage left.
    Bar {
        cells: u16,
        left: u8,
        fill: Rgb,
        rest: Rgb,
    },
    Mark {
        mark: Mark,
        color: Rgb,
    },
    /// One row of a curve.
    Curve {
        slice: Slice,
        colors: Colors,
    },
    /// A toggle switch pill (on or off), four cells wide.
    Switch {
        on: bool,
        track: Rgb,
        knob: Rgb,
        rim: Rgb,
    },
    /// A rounded keycap bezel drawn behind centered shortcut text.
    Keycap {
        cells: u16,
        fill: Rgb,
        edge: Rgb,
        lip: Rgb,
    },
}

/// Asks whether the terminal shows pictures. It answers `OK`, or not at all.
pub const ASK: &str = "\x1b_Gi=1,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

/// Removes every picture on screen, for a program that can't say which ones it sent.
pub const CLEAR: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

/// The size of a cell in pixels, when the terminal doesn't say. Twice the usual size, so that
/// it stays sharp on a good screen.
pub const CELL: (u16, u16) = (20, 40);

impl Picture {
    /// Cells from left to right.
    pub const fn cells(&self) -> u16 {
        match self {
            Self::Preview { cells, .. } => *cells,
            Self::Cap { .. } => 1,
            Self::Bar { cells, .. } => *cells,
            Self::Curve { slice, .. } => slice.cells,
            // Vapor's own mark is wider than its cell, and reaches into the spaces beside it.
            Self::Mark {
                mark: Mark::Vapor, ..
            } => 3,
            Self::Mark { mark, .. } => mark.cells(),
            Self::Switch { .. } => 4,
            Self::Keycap { cells, .. } => *cells,
        }
    }

    /// The pixels, for a cell of this size.
    pub fn draw(&self, cell: (u16, u16)) -> Image {
        let size = (
            u32::from(cell.0) * u32::from(self.cells()),
            u32::from(cell.1),
        );
        let (width, height) = (size.0 as f32, size.1 as f32);
        match *self {
            Self::Preview { ref preview, .. } => preview.image().clone(),
            Self::Curve { ref slice, colors } => slice.draw(cell, colors),
            Self::Cap { right, color } => {
                // Half a circle, or half an oval where a cell is narrower than that.
                let round = height / 2.0;
                let squeeze = (round / width).max(1.0);
                let long = width * squeeze + height;
                Image::paint(size, |x, y| {
                    let x = if right { width - x } else { x };
                    vec![(color, pill((x * squeeze, y), long, round, round))]
                })
            }
            Self::Bar {
                left, fill, rest, ..
            } => {
                let thick = (height * 0.2).round().max(2.0);
                let round = thick / 2.0;
                let middle = ((height - thick) / 2.0).round() + round;
                let share = |percent: u8| width * f32::from(percent.min(100)) / 100.0;
                let end = match left {
                    0 => 0.0,
                    // A little is never nothing, and something used is never drawn as full.
                    1..=99 => share(left).min(width - 2.0).max(thick),
                    100.. => width,
                };
                Image::paint(size, |x, y| {
                    vec![
                        (rest, pill((x, y), width, middle, round)),
                        (fill, pill((x, y), end, middle, round)),
                    ]
                })
            }
            Self::Mark { mark, color } => {
                let mask = mask(mark);
                // About as high as a capital letter with its line.
                let side = (height * 0.72).min(width * 0.86);
                let (left, top) = ((width - side) / 2.0, (height - side) / 2.0);
                let scale = MASK_SIDE as f32 / side;
                Image::paint(size, |x, y| {
                    let (x, y) = ((x - left) * scale, (y - top) * scale);
                    vec![(color, mask.around(x, y, scale))]
                })
            }
            Self::Switch {
                on,
                track,
                knob,
                rim,
            } => {
                let track_h = (height * 0.56).round().max(8.0);
                let radius = track_h / 2.0;
                let track_w = (track_h * 1.85).min((width - 4.0).max(track_h));
                let left = (width - track_w) / 2.0;
                let right = left + track_w;
                let middle = height / 2.0;
                let inset = (track_h * 0.12).max(1.5);
                let knob_r = (radius - inset).max(2.0);
                let knob_x = if on { right - radius } else { left + radius };
                let shadow = Rgb([0, 0, 0]);
                Image::paint(size, |x, y| {
                    let outer = capsule((x, y), left, right, middle, radius);
                    let inner = capsule(
                        (x, y),
                        left + 1.2,
                        right - 1.2,
                        middle,
                        (radius - 1.2).max(1.0),
                    );
                    let shade =
                        cover((x - knob_x).hypot(y - (middle + 0.9)) - (knob_r + 0.6)) * 0.22;
                    let thumb = cover((x - knob_x).hypot(y - middle) - knob_r);
                    vec![
                        (rim, outer),
                        (track, inner),
                        (shadow, shade * outer),
                        (knob, thumb),
                    ]
                })
            }
            Self::Keycap {
                fill, edge, lip, ..
            } => {
                let inset_x = (width * 0.04).clamp(1.5, 4.0);
                let top = (height * 0.10).max(1.5);
                let lip_h = (height * 0.07).clamp(1.5, 3.0);
                let bottom = (height - top - lip_h).max(top + 4.0);
                let radius = (height * 0.16).clamp(3.0, 8.0);
                let border = (height * 0.035).clamp(1.0, 1.8);
                Image::paint(size, |x, y| {
                    let base = rounded_box(
                        (x, y),
                        (inset_x, top + lip_h),
                        (width - inset_x, bottom + lip_h),
                        radius,
                    );
                    let frame =
                        rounded_box((x, y), (inset_x, top), (width - inset_x, bottom), radius);
                    let face = rounded_box(
                        (x, y),
                        (inset_x + border, top + border),
                        (width - inset_x - border, bottom - border),
                        (radius - border).max(1.0),
                    );
                    vec![(lip, base), (edge, frame), (fill, face)]
                })
            }
        }
    }

    /// Writes the commands that give the terminal this picture under a number.
    pub(crate) fn send(&self, id: u32, cell: (u16, u16), out: &mut String) {
        let more = format!("i={id}");
        if let Self::Preview { preview, .. } = self {
            chunks(out, "a=t", &more, preview.png());
        } else {
            transmit(out, "a=t", &more, &self.draw(cell));
        }
    }

    /// Geometry changes a preview's placement without changing its pixels.
    fn same_pixels(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Preview { preview: a, .. }, Self::Preview { preview: b, .. }) => a.same_image(b),
            _ => self == other,
        }
    }
}

const MASK_SIDE: usize = 40;
const MASK_PIXELS: usize = MASK_SIDE * MASK_SIDE;
const MASK_BYTES: usize = (1 + Client::ALL.len()) * MASK_PIXELS;
struct Mask(&'static [u8; MASK_PIXELS]);

fn decode_masks(bytes: &[u8]) -> Option<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, MASK_BYTES)
        .ok()
        .filter(|alpha| alpha.len() == MASK_BYTES)
}

fn mask(mark: Mark) -> Mask {
    // Decode once, in the order build.rs packs the marks.
    static ALPHA: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        decode_masks(include_bytes!(concat!(env!("OUT_DIR"), "/marks.z")))
            .expect("embedded marks must contain complete masks")
    });
    let index = match mark {
        Mark::Vapor => 0,
        Mark::Client(Client::Claude) => 1,
        Mark::Client(Client::Codex) => 2,
        Mark::Client(Client::Antigravity) => 3,
        Mark::Client(Client::OpenCode) => 4,
        Mark::Client(Client::Grok) => 5,
    };
    let (masks, _) = ALPHA.as_chunks::<MASK_PIXELS>();
    Mask(&masks[index])
}

impl Mask {
    fn solid(&self, x: i64, y: i64) -> f32 {
        if (0..MASK_SIDE as i64).contains(&x) && (0..MASK_SIDE as i64).contains(&y) {
            f32::from(self.0[y as usize * MASK_SIDE + x as usize]) / 255.0
        } else {
            0.0
        }
    }

    /// How solid the image is around a point, on average over a square with this side.
    fn around(&self, x: f32, y: f32, side: f32) -> f32 {
        const STEPS: u8 = 4;
        let step = |n: u8| ((f32::from(n) + 0.5) / f32::from(STEPS) - 0.5) * side;
        let mut sum = 0.0;
        for i in 0..STEPS * STEPS {
            let (x, y) = (x + step(i % STEPS), y + step(i / STEPS));
            sum += self.solid(x.floor() as i64, y.floor() as i64);
        }
        sum / f32::from(STEPS * STEPS)
    }
}

/// How much of a pixel is inside a shape, from its distance to the edge.
fn cover(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// How much of the pixel at `at` is inside a bar with round ends that starts at 0 and has
/// this length, around a middle line.
fn pill(at: (f32, f32), long: f32, middle: f32, round: f32) -> f32 {
    if long <= 0.0 {
        return 0.0;
    }
    let near = at.0.min(long - round).max(round);
    cover((at.0 - near).hypot(at.1 - middle) - round)
}

/// How much of the pixel at `at` is inside a horizontal capsule from `left` to `right`.
fn capsule(at: (f32, f32), left: f32, right: f32, middle: f32, radius: f32) -> f32 {
    if right <= left {
        return 0.0;
    }
    let lo = (left + radius).min((left + right) / 2.0);
    let hi = (right - radius).max((left + right) / 2.0);
    let near = at.0.clamp(lo, hi);
    cover((at.0 - near).hypot(at.1 - middle) - radius)
}

/// How much of the pixel at `at` is inside a rounded rectangle between `min` and `max`.
fn rounded_box(at: (f32, f32), min: (f32, f32), max: (f32, f32), radius: f32) -> f32 {
    let half_w = (max.0 - min.0) / 2.0;
    let half_h = (max.1 - min.1) / 2.0;
    if half_w <= 0.0 || half_h <= 0.0 {
        return 0.0;
    }
    let r = radius.min(half_w).min(half_h);
    let cx = (min.0 + max.0) / 2.0;
    let cy = (min.1 + max.1) / 2.0;
    let qx = (at.0 - cx).abs() - (half_w - r);
    let qy = (at.1 - cy).abs() - (half_h - r);
    let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
    cover(dist)
}

/// Pixels of four bytes: red, green, blue, and how solid they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub size: (u32, u32),
    bytes: Vec<u8>,
    /// Curves use one byte per pixel. The upper four bits select a color
    /// and the lower four give its opacity.
    palette: Option<[Rgb; 16]>,
}

/// The highest opacity of a palette entry.
pub const SOLID: u8 = 15;

impl Image {
    pub fn empty(size: (u32, u32)) -> Self {
        // A picture of no size can't be sent.
        let size = (size.0.max(1), size.1.max(1));
        Self {
            size,
            bytes: vec![0; size.0 as usize * size.1 as usize * 4],
            palette: None,
        }
    }

    pub(crate) fn indexed(size: (u32, u32), palette: [Rgb; 16], bytes: Vec<u8>) -> Self {
        debug_assert_eq!(bytes.len(), size.0 as usize * size.1 as usize);
        Self {
            size,
            bytes,
            palette: Some(palette),
        }
    }

    /// Asks for the layers of each pixel, from its center: a color, and how much of it covers
    /// the pixel, from 0 to 1. Later layers lie on top.
    pub fn paint(size: (u32, u32), layers: impl Fn(f32, f32) -> Vec<(Rgb, f32)>) -> Self {
        let mut out = Self::empty(size);
        let width = out.size.0;
        for (i, pixel) in (0_u32..).zip(out.bytes.as_chunks_mut::<4>().0) {
            let mut color = [0.0_f32; 3];
            let mut solid = 0.0_f32;
            for (Rgb(top), share) in layers((i % width) as f32 + 0.5, (i / width) as f32 + 0.5) {
                let share = share.clamp(0.0, 1.0);
                solid = share + solid * (1.0 - share);
                if solid > 0.0 {
                    for (old, new) in color.iter_mut().zip(top) {
                        *old += (f32::from(new) - *old) * share / solid;
                    }
                }
            }
            let solid = (solid * 255.0).round() as u8;
            // Empty pixels have no color, so that they pack well.
            if solid > 0 {
                let [r, g, b] = color.map(|c| c.round() as u8);
                *pixel = [r, g, b, solid];
            }
        }
        out
    }

    /// How solid a pixel is, from 0 to 1. Outside of the image nothing is.
    pub fn solid(&self, x: i64, y: i64) -> f32 {
        let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
            return 0.0;
        };
        if x >= self.size.0 || y >= self.size.1 {
            return 0.0;
        }
        let at = y as usize * self.size.0 as usize + x as usize;
        match self.palette {
            Some(_) => f32::from(self.bytes[at] & SOLID) / f32::from(SOLID),
            None => f32::from(self.bytes[at * 4 + 3]) / 255.0,
        }
    }

    #[cfg(test)]
    fn read(png: &[u8]) -> Option<Self> {
        let mut reader = png::Decoder::new(png).read_info().ok()?;
        let mut bytes = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut bytes).ok()?;
        let kind = (info.color_type, info.bit_depth);
        (kind == (png::ColorType::Rgba, png::BitDepth::Eight)).then_some(Self {
            size: (info.width, info.height),
            bytes,
            palette: None,
        })
    }

    pub fn png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, self.size.0, self.size.1);
        encoder.set_depth(png::BitDepth::Eight);
        if let Some(palette) = self.palette {
            encoder.set_color(png::ColorType::Indexed);
            let rgb = palette.into_iter().flat_map(|Rgb(ink)| ink.repeat(16));
            encoder.set_palette(rgb.collect::<Vec<_>>());
            encoder.set_trns((0..=u8::MAX).map(|n| (n & SOLID) * 17).collect::<Vec<_>>());
            // Most rows are the same as the one above.
            encoder.set_filter(png::FilterType::Up);
            encoder.set_compression(png::Compression::Fast);
        } else {
            encoder.set_color(png::ColorType::Rgba);
            // The phone may be on a slow connection, and these are small.
            encoder.set_compression(png::Compression::Best);
        }
        let written = encoder
            .write_header()
            .and_then(|mut w| w.write_image_data(&self.bytes));
        debug_assert!(written.is_ok(), "{written:?}");
        out
    }
}

/// Sends pixels as PNG, in pieces of the size that the protocol allows. The terminal is asked
/// not to answer, so that no reply mixes with what the person types.
pub(crate) fn transmit(out: &mut String, action: &str, more: &str, image: &Image) {
    chunks(out, action, more, &STANDARD.encode(image.png()));
}

fn chunks(out: &mut String, action: &str, more: &str, data: &str) {
    let (mut rest, mut first) = (data, true);
    while !rest.is_empty() {
        let (part, after) = rest.split_at(rest.len().min(4096));
        rest = after;
        out.push_str("\x1b_G");
        if first {
            let _ = write!(out, "{action},{more},f=100,q=2,");
        } else if action == "a=f" {
            // Kitty continues a still image with m alone. Only frames
            // repeat their action on each chunk.
            out.push_str("a=f,");
        }
        let _ = write!(out, "m={};{part}\x1b\\", u8::from(!rest.is_empty()));
        first = false;
    }
}

/// A picture, and the cell of its top left corner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub x: u16,
    pub y: u16,
    pub picture: Picture,
}

impl Shown {
    /// The picture's top-left cell and size in cells, after fitting its pixels.
    pub fn placement(&self, cell: (u16, u16)) -> ((u16, u16), (u16, u16)) {
        let at = (self.x, self.y);
        match &self.picture {
            Picture::Preview {
                preview,
                cells,
                rows,
            } => preview.fit(cell, at, (*cells, *rows)),
            picture => (at, (picture.cells(), 1)),
        }
    }
}

/// More pictures than one screen needs. Beyond this, those that aren't on it are dropped.
const MANY: usize = 128;

/// The pictures that the terminal has, and where it shows them.
#[derive(Debug, Default)]
pub struct Album {
    /// Each picture with its number.
    sent: Vec<(Picture, u32)>,
    /// What is on screen: a picture's number, the number of this copy of it, and its place.
    shown: Vec<(u32, u32, Shown)>,
    /// The highest number that was given out, for pictures and for copies.
    last: u32,
}

impl Album {
    /// A number that nothing else has.
    pub(crate) fn number(&mut self) -> u32 {
        self.last += 1;
        self.last
    }

    /// Removes every picture from the terminal, also those that aren't on screen.
    pub fn clear(&mut self, out: &mut String) {
        for (_, id) in self.sent.drain(..) {
            drop_image(out, id);
        }
        self.shown.clear();
    }

    /// Adds the commands that turn the pictures on screen into these. It adds nothing when
    /// they are the same.
    pub fn changes(&mut self, wanted: &[Shown], cell: (u16, u16), out: &mut String) {
        let (keep, mut free) = std::mem::take(&mut self.shown)
            .into_iter()
            .partition(|(_, _, shown)| wanted.contains(shown));
        self.shown = keep;
        for want in wanted {
            if self.shown.iter().any(|(_, _, shown)| shown == want) {
                continue;
            }
            let known = self.sent.iter().find(|(p, _)| p.same_pixels(&want.picture));
            let id = match known {
                Some(&(_, id)) => id,
                None => {
                    let id = self.number();
                    want.picture.send(id, cell, out);
                    self.sent.push((want.picture.clone(), id));
                    id
                }
            };
            // A copy that isn't needed at its old place moves to the new one.
            let spare = free.iter().position(|(of, _, _)| *of == id);
            let copy = match spare {
                Some(at) => free.swap_remove(at).1,
                None => self.number(),
            };
            let (at, size) = want.placement(cell);
            place(out, (id, copy), at, size);
            self.shown.push((id, copy, want.clone()));
        }
        for (id, copy, _) in free {
            let _ = write!(out, "\x1b_Ga=d,d=i,i={id},p={copy},q=2\x1b\\");
        }
        let full = self.sent.len() > MANY;
        self.sent.retain(|(picture, id)| {
            let keep = match picture {
                // [queue.show-all] Keep the other side for inspection only while
                // this pair is on screen. Discard both as soon as it closes.
                Picture::Preview { preview, .. } => wanted.iter().any(|shown| {
                    matches!(&shown.picture, Picture::Preview { preview: p, .. } if preview.same_pair(p))
                }),
                _ => !full || self.shown.iter().any(|(of, _, _)| of == id),
            };
            if !keep {
                drop_image(out, *id);
            }
            keep
        });
    }
}

/// Shows a copy of a picture at a cell, or moves it there. The text stays above it.
pub(crate) fn place(
    out: &mut String,
    (id, copy): (u32, u32),
    (x, y): (u16, u16),
    (cols, rows): (u16, u16),
) {
    let (x, y) = (x + 1, y + 1);
    let _ = write!(out, "\x1b[{y};{x}H");
    place_here(out, (id, copy), (cols, rows));
}

/// The rows below a client know their column but the dock chooses their row.
pub(crate) fn place_here(out: &mut String, (id, copy): (u32, u32), (cols, rows): (u16, u16)) {
    let _ = write!(
        out,
        "\x1b_Ga=p,i={id},p={copy},c={cols},r={rows},z=-1,C=1,q=2\x1b\\"
    );
}

/// Removes a picture with all of its copies.
pub(crate) fn drop_image(out: &mut String, id: u32) {
    let _ = write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    const INK: Rgb = Rgb([20; 3]);
    const REST: Rgb = Rgb([220; 3]);

    fn bar(left: u8) -> Picture {
        Picture::Bar {
            cells: 8,
            left,
            fill: INK,
            rest: REST,
        }
    }

    /// The bar's middle line: `#` for what is left, `-` for the rest, and `.` for nothing.
    fn middle(picture: Picture) -> String {
        let image = picture.draw((5, 20));
        let pixels = image.bytes.as_chunks::<4>().0;
        let line = pixels.chunks_exact(image.size.0 as usize).nth(10);
        let glyph = |pixel: &[u8; 4]| match (pixel[3], pixel[0]) {
            (0..=100, _) => '.',
            (_, 0..=120) => '#',
            _ => '-',
        };
        line.unwrap().iter().map(glyph).collect()
    }

    #[test]
    fn a_bar_is_exact_to_the_pixel() {
        let line = |full: usize, rest: usize| format!("{}{}", "#".repeat(full), "-".repeat(rest));
        assert_eq!(middle(bar(100)), line(40, 0));
        assert_eq!(middle(bar(0)), line(0, 40));
        assert_eq!(middle(bar(50)), line(20, 20));
        assert_eq!(middle(bar(1)), line(4, 36), "a dot, not nothing");
        assert_eq!(middle(bar(99)), line(38, 2), "nearly full isn't full");
    }

    #[test]
    fn the_ends_of_a_pill_meet_its_middle_without_a_seam() {
        for cell in [(10, 20), (9, 21), (8, 24), (16, 20)] {
            let cap = |right| Picture::Cap { right, color: INK }.draw(cell);
            let (left, right) = (cap(false), cap(true));
            let (width, height) = (i64::from(cell.0), i64::from(cell.1));
            for y in 0..height {
                assert!(left.solid(width - 1, y) > 0.8, "{cell:?} {y}");
                for x in 0..width {
                    let mirrored = right.solid(width - 1 - x, y);
                    assert!((left.solid(x, y) - mirrored).abs() < 0.01);
                }
            }
            assert!(left.solid(0, 0) < 0.1, "the corner is round");
        }
    }

    #[test]
    fn packed_marks_require_the_exact_pixel_count() {
        for size in [MASK_BYTES - 1, MASK_BYTES + 1] {
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0; size], 9);
            assert!(decode_masks(&packed).is_none());
        }
        assert!(decode_masks(&[]).is_none());
    }

    #[test]
    fn every_embedded_mask_matches_all_the_pixels_of_its_source() {
        fn check(mark: Mark, png: &[u8]) {
            let source = Image::read(png).unwrap();
            let first = mask(mark);
            let mask = mask(mark);
            assert!(std::ptr::eq(first.0, mask.0));
            let (rgba, remainder) = source.bytes.as_chunks::<4>();
            assert!(remainder.is_empty());
            assert!(mask.0.iter().copied().eq(rgba.iter().map(|pixel| pixel[3])));
            for y in -1..=i64::from(source.size.1) {
                for x in -1..=i64::from(source.size.0) {
                    assert_eq!(mask.solid(x, y), source.solid(x, y), "{mark:?} at {x},{y}");
                }
            }
        }
        check(Mark::Client(Client::Grok), include_bytes!("marks/grok.png"));
        check(Mark::Vapor, include_bytes!("marks/vapor.png"));
        check(
            Mark::Client(Client::Claude),
            include_bytes!("marks/claude.png"),
        );
        check(
            Mark::Client(Client::Codex),
            include_bytes!("marks/codex.png"),
        );
        check(
            Mark::Client(Client::Antigravity),
            include_bytes!("marks/antigravity.png"),
        );
        check(
            Mark::Client(Client::OpenCode),
            include_bytes!("marks/opencode.png"),
        );
    }

    #[test]
    fn every_mark_can_be_seen_in_a_small_cell() {
        let clients = Client::ALL.into_iter().map(Mark::Client);
        for mark in clients.chain([Mark::Vapor]) {
            let image = Picture::Mark { mark, color: INK }.draw((10, 20));
            let pixels = image.bytes.as_chunks::<4>().0;
            let all = pixels.len();
            let solid = pixels.iter().filter(|p| p[3] > 200).count();
            assert!((20..all * 3 / 4).contains(&solid), "{mark:?}: {solid}");
        }
    }

    #[test]
    fn an_image_comes_back_from_its_png() {
        let image = bar(40).draw((9, 19));
        assert_eq!(Image::read(&image.png()), Some(image));
    }

    /// A terminal that knows only pictures. It checks each command as it comes.
    #[derive(Default)]
    pub(crate) struct Wall {
        images: Vec<u32>,
        /// Only an animation frame repeats its action on later chunks.
        continuation: Option<&'static str>,
        /// The place and width of each copy, by its picture and its own number.
        copies: BTreeMap<(u32, u32), (u16, u16, u16)>,
        pub(crate) sent: usize,
    }

    impl Wall {
        /// Reads the commands for pictures out of anything that Vapor writes.
        pub(crate) fn play(&mut self, bytes: &str) {
            let (mut rest, mut at) = (bytes, (0, 0));
            while let Some(start) = rest.find('\x1b') {
                rest = &rest[start + 1..];
                if let Some(tail) = rest.strip_prefix('[') {
                    let end = tail.find(|c: char| c.is_ascii_alphabetic()).unwrap();
                    if &tail[end..=end] == "G" {
                        at.0 = tail[..end].parse::<u16>().unwrap() - 1;
                    }
                    if let ("H", Some((row, col))) = (&tail[end..=end], tail[..end].split_once(';'))
                    {
                        let cell = |n: &str| n.parse::<u16>().unwrap() - 1;
                        at = (cell(col), cell(row));
                    }
                } else if let Some(tail) = rest.strip_prefix("_G") {
                    let (command, after) = tail.split_once("\x1b\\").unwrap();
                    rest = after;
                    self.command(command, at);
                }
            }
            assert!(self.continuation.is_none(), "incomplete image transmission");
        }

        fn command(&mut self, command: &str, at: (u16, u16)) {
            let (keys, data) = command.split_once(';').unwrap_or((command, ""));
            assert!(data.len() <= 4096);
            if let Some(prefix) = self.continuation {
                let more = keys.strip_prefix(prefix).expect("wrong continuation keys");
                assert!(matches!(more, "1" | "0"));
                if more == "0" {
                    self.continuation = None;
                }
                return;
            }
            let keys: BTreeMap<&str, &str> =
                keys.split(',').filter_map(|k| k.split_once('=')).collect();
            if keys.get("m") == Some(&"1") {
                self.continuation = Some(match keys["a"] {
                    "t" => "m=",
                    "f" => "a=f,m=",
                    other => panic!("unexpected chunked action {other}"),
                });
            }
            let number = |name| keys.get(name).map(|v| v.parse::<u32>().unwrap());
            let (id, copy) = (number("i"), number("p"));
            match (keys["a"], id) {
                ("t", Some(id)) => {
                    assert!(!self.images.contains(&id), "sent twice");
                    self.images.push(id);
                    self.sent += 1;
                }
                ("p", Some(id)) => {
                    assert!(self.images.contains(&id), "shown before it was sent");
                    assert_eq!((keys["C"], keys["z"]), ("1", "-1"));
                    let cells = number("c").unwrap() as u16;
                    self.copies.insert((id, copy.unwrap()), (at.0, at.1, cells));
                }
                ("d", None) => {
                    assert_eq!(keys["d"], "A");
                    self.images.clear();
                    self.copies.clear();
                }
                ("d", Some(id)) if keys["d"] == "i" => {
                    assert!(self.copies.remove(&(id, copy.unwrap())).is_some());
                }
                ("d", Some(id)) => {
                    assert_eq!(keys["d"], "I");
                    self.images.retain(|i| *i != id);
                    self.copies.retain(|(of, _), _| *of != id);
                }
                ("f" | "a", Some(id)) => assert!(self.images.contains(&id)),
                other => panic!("{other:?}"),
            }
        }

        /// The place and the width of each picture on screen.
        pub(crate) fn places(&self) -> Vec<(u16, u16, u16)> {
            let mut places: Vec<_> = self.copies.values().copied().collect();
            places.sort_unstable();
            places
        }
    }

    #[test]
    fn only_animation_frames_repeat_the_action_after_the_first_chunk() {
        let mut out = String::new();
        let data = "AAAA".repeat(2049);
        chunks(&mut out, "a=t", "i=7", &data);
        chunks(&mut out, "a=f", "i=7,z=10", &data);
        Wall::default().play(&out);
        assert_eq!(out.matches("\x1b_Gm=").count(), 2);
        assert_eq!(out.matches("\x1b_Ga=f,m=").count(), 2);
    }

    #[test]
    fn a_picture_is_sent_once_and_then_only_moved() {
        let (mut album, mut wall) = (Album::default(), Wall::default());
        let mut show = |wanted: &[Shown]| {
            let mut out = String::new();
            album.changes(wanted, (10, 20), &mut out);
            wall.play(&out);
            (out, wall.sent, wall.copies.len())
        };
        let at = |y, left| Shown {
            x: 3,
            y,
            picture: bar(left),
        };
        let (_, sent, copies) = show(&[at(1, 50), at(2, 50), at(3, 9)]);
        assert_eq!((sent, copies), (2, 3));
        assert_eq!(show(&[at(1, 50), at(2, 50), at(3, 9)]).0, "");
        // There is one row less above the last one.
        let (bytes, sent, copies) = show(&[at(1, 50), at(2, 9)]);
        assert_eq!((sent, copies), (2, 2));
        assert_eq!(bytes.matches("a=p").count(), 1);
        assert_eq!(bytes.matches("a=d").count(), 1);
        let (bytes, _, copies) = show(&[]);
        assert_eq!((bytes.matches("a=d").count(), copies), (2, 0));
        assert_eq!(show(&[at(5, 50)]).1, 2, "the terminal has it already");
    }

    fn preview(before: String) -> Option<Preview> {
        let after = STANDARD.encode(Image::empty((16, 12)).png());
        Preview::pair(vapor_proto::home::Comparison { before, after }).map(|[first, _]| first)
    }

    // [queue.show-all] Only the normalized static image can reach Kitty.
    #[test]
    fn a_preview_rejects_unreadable_images_extra_bytes_and_oversized_sides() {
        let bytes = Image::empty((48, 32)).png();
        let load = |bytes: &[u8]| preview(STANDARD.encode(bytes));
        assert!(preview("https://example.invalid/image.png".into()).is_none());
        assert!(preview("\x1b_Ga=d,d=A".into()).is_none());
        assert!(load(&bytes[..bytes.len() - 1]).is_none());
        assert!(load(&[bytes.as_slice(), b"extra"].concat()).is_none());
        assert!(load(&Image::empty((4097, 1)).png()).is_none());
        let mut broken = bytes.clone();
        broken[43] ^= 1;
        assert!(load(&broken).is_none());
        let good = load(&bytes).unwrap();
        assert_eq!(good.size(), (48, 32));
        assert!(!format!("{good:?}").contains("iVBOR"));
    }

    // [queue.show-all] Inspection reuses the upload. Closing releases its terminal data.
    #[test]
    fn preview_is_centered_at_the_cell_ratio_and_removed_on_exit() {
        let mut image = Image::empty((80, 40));
        let mut seed = 1_u32;
        for byte in &mut image.bytes {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (seed >> 24) as u8;
        }
        let png = STANDARD.encode(image.png());
        assert!(png.len() > 4096);
        let preview = preview(png.clone()).unwrap();
        let mut album = Album::default();
        let mut wall = Wall::default();
        let at = |cells, rows| Shown {
            x: 4,
            y: 1,
            picture: Picture::Preview {
                preview: preview.clone(),
                cells,
                rows,
            },
        };
        let mut show = |wanted: &[Shown]| {
            let mut out = String::new();
            album.changes(wanted, (10, 20), &mut out);
            wall.play(&out);
            (out, wall.sent, wall.places(), wall.images.len())
        };
        let (out, sent, places, _) = show(&[at(40, 16)]);
        let chunks: String = out
            .split("\x1b_G")
            .skip(1)
            .filter_map(|part| part.split_once("\x1b\\").unwrap().0.split_once(';'))
            .map(|(_, data)| data)
            .collect();
        assert_eq!(chunks, png);
        assert_eq!((sent, places), (1, vec![(4, 4, 40)]));
        assert!(out.contains(",c=40,r=10,"));
        assert_eq!(show(&[at(40, 16)]).0, "");
        let (out, sent, places, _) = show(&[at(60, 12)]);
        assert_eq!((sent, places), (1, vec![(10, 1, 48)]));
        assert!(out.contains(",c=48,r=12,"));
        assert_eq!(show(&[]).3, 0);
    }

    // [queue.show-all] A size change must stay visible at the same magnification.
    #[test]
    fn unequal_images_share_a_scale_until_inspected_on_their_own() {
        let image = |size| STANDARD.encode(Image::empty(size).png());
        let [before, after] = Preview::pair(vapor_proto::home::Comparison {
            before: image((120, 40)),
            after: image((60, 80)),
        })
        .unwrap();
        let at = |preview: Preview, x, rows| Shown {
            x,
            y: 2,
            picture: Picture::Preview {
                preview,
                cells: 36,
                rows,
            },
        };
        let both = |a, b| {
            let mut images = [
                at(before.paired((36, 24)), 1, a),
                at(after.paired((36, 24)), 40, b),
            ];
            Preview::align(&mut images);
            images
        };
        let [left, right] = both(24, 24);
        let tall = (10, 20);
        assert_eq!(left.placement(tall), ((1, 11), (36, 6)));
        assert_eq!(right.placement(tall), ((49, 8), (18, 12)));
        let wide = (15, 10);
        assert_eq!(left.placement(wide), ((7, 8), (24, 12)));
        assert_eq!(right.placement(wide), ((52, 2), (12, 24)));
        // Clipping the shorter source to four rows still leaves eight
        // for the taller one. Either side can constrain the shared scale.
        let [left, right] = both(4, 24);
        assert_eq!(left.placement(tall), ((7, 2), (24, 4)));
        assert_eq!(right.placement(tall), ((52, 10), (12, 8)));
        let [left, right] = both(24, 4);
        assert_eq!(left.placement(tall), ((13, 13), (12, 2)));
        assert_eq!(right.placement(tall), ((55, 2), (6, 4)));
        assert_eq!(at(before, 1, 24).placement(wide), ((1, 5), (36, 18)));
        assert_eq!(at(after, 1, 24).placement(tall), ((1, 2), (36, 24)));
        let plain = Shown {
            x: 7,
            y: 10,
            picture: bar(30),
        };
        assert_eq!(plain.placement(wide), ((7, 10), (plain.picture.cells(), 1)));
    }

    #[test]
    fn many_different_pictures_do_not_pile_up() {
        let (mut album, mut wall) = (Album::default(), Wall::default());
        for i in 0..200 {
            let picture = Picture::Cap {
                right: false,
                color: Rgb([i; 3]),
            };
            let mut out = String::new();
            album.changes(
                &[Shown {
                    x: 0,
                    y: 0,
                    picture,
                }],
                (2, 4),
                &mut out,
            );
            wall.play(&out);
            assert!(wall.images.len() <= MANY);
            assert_eq!(wall.copies.len(), 1);
        }
    }

    proptest! {
        #[test]
        fn the_terminal_ends_up_with_what_was_wanted(
            frames in proptest::collection::vec(
                proptest::collection::btree_set((0_u16..4, 0_u16..4, 0_u8..4), 0..8), 1..8),
        ) {
            let (mut album, mut wall) = (Album::default(), Wall::default());
            for frame in frames {
                let wanted: Vec<Shown> = frame
                    .iter()
                    .map(|&(x, y, left)| Shown { x, y, picture: bar(left) })
                    .collect();
                let mut out = String::new();
                album.changes(&wanted, (2, 4), &mut out);
                wall.play(&out);
                let mut places: Vec<_> = wanted.iter().map(|s| (s.x, s.y, 8)).collect();
                places.sort_unstable();
                prop_assert_eq!(wall.places(), places);
                prop_assert!(wall.sent <= 4, "sent {} pictures", wall.sent);
            }
        }

        #[test]
        fn any_cell_size_and_share_can_be_drawn(
            cell in (1_u16..40, 1_u16..60),
            left in 0_u8..=255,
        ) {
            let mark = Picture::Mark { mark: Mark::Client(Client::Codex), color: INK };
            let cap = Picture::Cap { right: true, color: INK };
            let switch = Picture::Switch {
                on: left >= 128,
                track: INK,
                knob: REST,
                rim: INK,
            };
            let keycap = Picture::Keycap {
                cells: 4,
                fill: REST,
                edge: INK,
                lip: INK,
            };
            for picture in [bar(left), cap, mark, switch, keycap] {
                let size = (u32::from(cell.0 * picture.cells()), u32::from(cell.1));
                let image = picture.draw(cell);
                prop_assert_eq!(image.size, size);
                prop_assert!(image.png().starts_with(b"\x89PNG"));
            }
        }
    }

    #[test]
    fn a_switch_places_its_knob_on_the_right_when_on_and_left_when_off() {
        let on = Picture::Switch {
            on: true,
            track: Rgb([62, 152, 87]),
            knob: Rgb([252, 252, 252]),
            rim: Rgb([40, 100, 56]),
        }
        .draw(CELL);
        let off = Picture::Switch {
            on: false,
            track: Rgb([70, 70, 70]),
            knob: Rgb([252, 252, 252]),
            rim: Rgb([110, 110, 110]),
        }
        .draw(CELL);
        let pixel = |img: &Image, x: u32, y: u32| -> [u8; 4] {
            let at = (y * img.size.0 + x) as usize * 4;
            img.bytes[at..at + 4].try_into().unwrap()
        };
        let mid_y = CELL.1 as u32 / 2;
        let left_x = 28;
        let right_x = 52;
        // When ON, the white knob sits on the right and the green track shows on the left.
        assert!(pixel(&on, right_x, mid_y)[0] > 220);
        assert!(pixel(&on, left_x, mid_y)[1] > pixel(&on, left_x, mid_y)[0]);
        // When OFF, the white knob sits on the left and the dim track shows on the right.
        assert!(pixel(&off, left_x, mid_y)[0] > 220);
        assert!(pixel(&off, right_x, mid_y)[0] < 130);
    }

    #[test]
    fn a_keycap_renders_a_rounded_bezel_with_clear_corners() {
        let img = Picture::Keycap {
            cells: 4,
            fill: Rgb([48, 48, 52]),
            edge: Rgb([100, 100, 108]),
            lip: Rgb([74, 74, 80]),
        }
        .draw(CELL);
        assert_eq!(img.size, (80, 40));
        // Outer corner is transparent, center interior is solid.
        assert_eq!(img.solid(0, 0), 0.0);
        assert!(img.solid(40, 20) > 0.95);
    }
}
