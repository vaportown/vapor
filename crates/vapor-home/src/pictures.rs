// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pictures through the Kitty graphics protocol: the round ends of a pill, usage bars, the
//! marks of Vapor and of the clients, and the glow around a working dot.
//!
//! A picture lies under the text and never says something that the text doesn't. It is drawn
//! at the terminal's own cell size, sent once, and after that only moved.

use crate::curve::Slice;
use crate::motion;
use crate::theme::Rgb;
use crate::view::Mark;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::fmt::Write;
use vapor_proto::home::Client;

/// What a picture shows. Equal ones have the same pixels, so one of them serves every row.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Picture {
    /// The round end of a pill.
    Cap {
        right: bool,
        color: Rgb,
    },
    /// A usage bar with this percentage left.
    Bar {
        cells: u16,
        left: u8,
        pace: Option<u8>,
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
        ink: Rgb,
    },
    /// Breathes behind the dot of something that works.
    Glow {
        color: Rgb,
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
    /// Cells from left to right. Every picture is one row high.
    pub const fn cells(&self) -> u16 {
        match self {
            Self::Cap { .. } => 1,
            Self::Bar { cells, .. } => *cells,
            Self::Curve { slice, .. } => slice.cells,
            // Vapor's own mark is wider than its cell, and reaches into the spaces beside it.
            Self::Mark {
                mark: Mark::Vapor, ..
            }
            | Self::Glow { .. } => 3,
            Self::Mark { mark, .. } => mark.cells(),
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
            Self::Curve { ref slice, ink } => slice.draw(cell, ink),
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
                left,
                pace,
                fill,
                rest,
                ..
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
                let wide = (height * 0.08).round().max(2.0);
                let tall = (height * 0.5).round();
                let tick = pace.map(|pace| {
                    let at = (share(pace) - wide / 2.0).round();
                    at.min(width - wide).max(0.0)
                });
                Image::paint(size, |x, y| {
                    let mark = |grow: f32| {
                        tick.map_or(0.0, |at| {
                            cover((at - grow - x).max(x - at - wide - grow))
                                * cover((y - middle).abs() - tall / 2.0)
                        })
                    };
                    // The mark stands free of the bar, so it can be seen on either half.
                    let apart = 1.0 - mark(wide);
                    vec![
                        (rest, pill((x, y), width, middle, round) * apart),
                        (fill, pill((x, y), end, middle, round) * apart),
                        (fill, mark(0.0)),
                    ]
                })
            }
            Self::Mark { mark, color } => match mask(mark) {
                Some(mask) => {
                    // About as high as a capital letter with its line.
                    let side = (height * 0.72).min(width * 0.86);
                    let (left, top) = ((width - side) / 2.0, (height - side) / 2.0);
                    let scale = mask.size.0 as f32 / side;
                    Image::paint(size, |x, y| {
                        let (x, y) = ((x - left) * scale, (y - top) * scale);
                        vec![(color, mask.around(x, y, scale))]
                    })
                }
                None => Image::empty(size),
            },
            // Halfway through a breath, for a drawing that doesn't move.
            Self::Glow { color } => {
                let mut frames = motion::glow(color, cell).frames;
                frames.swap_remove(frames.len() / 2)
            }
        }
    }

    /// Writes the commands that give the terminal this picture under a number.
    fn send(&self, id: u32, cell: (u16, u16), out: &mut String) {
        if let Self::Glow { color } = self {
            motion::play(out, id, motion::Times::Forever, &motion::glow(*color, cell));
        } else {
            transmit(out, "a=t", &format!("i={id}"), &self.draw(cell));
        }
    }
}

/// The pixels of a mark. Only how solid each one is counts.
fn mask(mark: Mark) -> Option<Image> {
    let png: &[u8] = match mark {
        Mark::Vapor => include_bytes!("marks/vapor.png"),
        Mark::Client(Client::Claude) => include_bytes!("marks/claude.png"),
        Mark::Client(Client::Codex) => include_bytes!("marks/codex.png"),
        Mark::Client(Client::Antigravity) => include_bytes!("marks/antigravity.png"),
        Mark::Client(Client::OpenCode) => include_bytes!("marks/opencode.png"),
    };
    Image::read(png)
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

/// Pixels of four bytes: red, green, blue, and how solid they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub size: (u32, u32),
    bytes: Vec<u8>,
    /// Every pixel has this color. Then it has one byte: how solid it is, up to [`SOLID`].
    ink: Option<Rgb>,
}

/// The highest value of a pixel in a picture with one color.
pub const SOLID: u8 = 63;

impl Image {
    pub fn empty(size: (u32, u32)) -> Self {
        // A picture of no size can't be sent.
        let size = (size.0.max(1), size.1.max(1));
        Self {
            size,
            bytes: vec![0; size.0 as usize * size.1 as usize * 4],
            ink: None,
        }
    }

    /// A picture in one color. It is a quarter of the size, and packs in a fraction of the
    /// time. A preview has a dozen of them, and the next key may bring other ones.
    pub fn of_one_ink(size: (u32, u32), ink: Rgb, bytes: Vec<u8>) -> Self {
        debug_assert_eq!(bytes.len(), size.0 as usize * size.1 as usize);
        Self {
            size,
            bytes,
            ink: Some(ink),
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
        match self.ink {
            Some(_) => f32::from(self.bytes[at]) / f32::from(SOLID),
            None => f32::from(self.bytes[at * 4 + 3]) / 255.0,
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

    fn read(png: &[u8]) -> Option<Self> {
        let mut reader = png::Decoder::new(png).read_info().ok()?;
        let mut bytes = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut bytes).ok()?;
        let kind = (info.color_type, info.bit_depth);
        (kind == (png::ColorType::Rgba, png::BitDepth::Eight)).then_some(Self {
            size: (info.width, info.height),
            bytes,
            ink: None,
        })
    }

    pub fn png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, self.size.0, self.size.1);
        encoder.set_depth(png::BitDepth::Eight);
        if let Some(Rgb(ink)) = self.ink {
            let clear = |n: u8| (u16::from(n) * 255 / u16::from(SOLID)) as u8;
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_palette(ink.repeat(usize::from(SOLID) + 1));
            encoder.set_trns((0..=SOLID).map(clear).collect::<Vec<_>>());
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
    let data = STANDARD.encode(image.png());
    let (mut rest, mut first) = (data.as_str(), true);
    while !rest.is_empty() {
        let (part, after) = rest.split_at(rest.len().min(4096));
        rest = after;
        let _ = write!(out, "\x1b_G{action},");
        if first {
            let _ = write!(out, "{more},f=100,q=2,");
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
            let known = self.sent.iter().find(|(p, _)| *p == want.picture);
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
            place(out, (id, copy), (want.x, want.y), (want.picture.cells(), 1));
            self.shown.push((id, copy, want.clone()));
        }
        for (id, copy, _) in free {
            let _ = write!(out, "\x1b_Ga=d,d=i,i={id},p={copy},q=2\x1b\\");
        }
        if self.sent.len() > MANY {
            let shown = &self.shown;
            self.sent.retain(|(_, id)| {
                let used = shown.iter().any(|(of, _, _)| of == id);
                if !used {
                    drop_image(out, *id);
                }
                used
            });
        }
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
    let _ = write!(
        out,
        "\x1b[{y};{x}H\x1b_Ga=p,i={id},p={copy},c={cols},r={rows},z=-1,C=1,q=2\x1b\\"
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

    fn bar(left: u8, pace: Option<u8>) -> Picture {
        Picture::Bar {
            cells: 8,
            left,
            pace,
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
        assert_eq!(middle(bar(100, None)), line(40, 0));
        assert_eq!(middle(bar(0, None)), line(0, 40));
        assert_eq!(middle(bar(50, None)), line(20, 20));
        assert_eq!(middle(bar(1, None)), line(4, 36), "a dot, not nothing");
        assert_eq!(middle(bar(99, None)), line(38, 2), "nearly full isn't full");
        // The mark has a gap on both sides.
        let marked = format!("{}..##..{}", line(20, 7), line(0, 7));
        assert_eq!(middle(bar(50, Some(75))), marked);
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
        let image = bar(40, Some(60)).draw((9, 19));
        assert_eq!(Image::read(&image.png()), Some(image));
    }

    /// A terminal that knows only pictures. It checks each command as it comes.
    #[derive(Default)]
    pub(crate) struct Wall {
        images: Vec<u32>,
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
        }

        fn command(&mut self, command: &str, at: (u16, u16)) {
            let (keys, data) = command.split_once(';').unwrap_or((command, ""));
            assert!(data.len() <= 4096);
            let keys: BTreeMap<&str, &str> =
                keys.split(',').filter_map(|k| k.split_once('=')).collect();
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
                // The rest of a picture that didn't fit into one command.
                ("t" | "f", None) => {}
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
            picture: bar(left, None),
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
                    .map(|&(x, y, left)| Shown { x, y, picture: bar(left, None) })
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
            pace in proptest::option::of(0_u8..=255),
        ) {
            let mark = Picture::Mark { mark: Mark::Client(Client::Codex), color: INK };
            let cap = Picture::Cap { right: true, color: INK };
            for picture in [bar(left, pace), cap, mark] {
                let size = (u32::from(cell.0 * picture.cells()), u32::from(cell.1));
                let image = picture.draw(cell);
                prop_assert_eq!(image.size, size);
                prop_assert!(image.png().starts_with(b"\x89PNG"));
            }
        }
    }
}
