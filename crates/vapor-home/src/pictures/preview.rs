// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.show-all] Validate a comparison once, before any of its bytes reach a frame.

use super::{Image, Picture, STANDARD, Shown};
use base64::Engine as _;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use vapor_proto::home::{
    Comparison, DECISION_IMAGE_BYTES, DECISION_IMAGE_PIXELS, DECISION_IMAGE_SIDE,
};

struct Source {
    png: String,
    image: Image,
}

/// Each row shares both images. Frames compare by identity, even when they move.
#[derive(Clone)]
pub struct Preview {
    pair: Arc<[Source; 2]>,
    side: usize,
    /// The other side's visible cells in Both. A solo view fits independently.
    other: Option<(u16, u16)>,
}

impl Preview {
    pub(crate) fn pair(images: Comparison) -> Option<[Self; 2]> {
        let pair = Arc::new([Source::read(images.before)?, Source::read(images.after)?]);
        Some([0, 1].map(|side| Self {
            pair: pair.clone(),
            side,
            other: None,
        }))
    }

    pub(crate) fn paired(&self, room: (u16, u16)) -> Self {
        Self {
            other: Some(room),
            ..self.clone()
        }
    }

    /// The queue has at most one comparison. If the viewport cuts off rows
    /// from one panel, use each panel's actual room to fit the pair.
    pub(crate) fn align(shown: &mut [Shown]) {
        let mut panels = shown
            .iter_mut()
            .filter_map(|shown| match &mut shown.picture {
                Picture::Preview {
                    preview,
                    cells,
                    rows,
                } if preview.other.is_some() => Some((preview, (*cells, *rows))),
                _ => None,
            });
        if let Some((a, room_a)) = panels.next()
            && let Some((b, room_b)) = panels.next()
            && a.same_pair(b)
            && a.side != b.side
        {
            a.other = Some(room_b);
            b.other = Some(room_a);
        }
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        self.image().size
    }

    pub(super) fn image(&self) -> &Image {
        &self.pair[self.side].image
    }

    pub(super) fn png(&self) -> &str {
        &self.pair[self.side].png
    }

    pub(super) fn same_pair(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pair, &other.pair)
    }

    pub(super) fn same_image(&self, other: &Self) -> bool {
        self.side == other.side && self.same_pair(other)
    }

    /// Center within the visible cells, allowing for the terminal's cell aspect ratio.
    pub(super) fn fit(
        &self,
        (cw, ch): (u16, u16),
        (x, y): (u16, u16),
        (cols, rows): (u16, u16),
    ) -> ((u16, u16), (u16, u16)) {
        // Choose the smallest available-pixel to source-pixel ratio across
        // both axes of both images. Round only the final Kitty cell counts.
        let (cw, ch) = (u64::from(cw.max(1)), u64::from(ch.max(1)));
        let limits = |(cols, rows): (u16, u16), (w, h): (u32, u32)| {
            [
                (u64::from(cols) * cw, u64::from(w)),
                (u64::from(rows) * ch, u64::from(h)),
            ]
        };
        let own = limits((cols, rows), self.size());
        let other = self
            .other
            .map(|room| limits(room, self.pair[1 - self.side].image.size));
        let (pixels, source) = own
            .into_iter()
            .chain(other.into_iter().flatten())
            .min_by(|&(a, b), &(c, d)| (a * d).cmp(&(b * c)))
            .unwrap();
        let fit = |side: u32, cell: u64, room: u16| {
            let divisor = source * cell;
            let cells = (pixels * u64::from(side) + divisor / 2) / divisor;
            cells.max(1).min(u64::from(room)) as u16
        };
        let (w, h) = self.size();
        let (width, height) = (fit(w, cw, cols), fit(h, ch, rows));
        let x = x.saturating_add((cols - width) / 2);
        let y = y.saturating_add((rows - height) / 2);
        ((x, y), (width, height))
    }
}

impl fmt::Debug for Preview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Preview").field(&self.size()).finish()
    }
}

impl PartialEq for Preview {
    fn eq(&self, other: &Self) -> bool {
        self.other == other.other && self.same_image(other)
    }
}

impl Eq for Preview {}

impl Hash for Preview {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.pair).hash(state);
        self.side.hash(state);
        self.other.hash(state);
    }
}

impl Source {
    fn read(png: String) -> Option<Self> {
        if png.len() > DECISION_IMAGE_BYTES.div_ceil(3) * 4 {
            return None;
        }
        let bytes = STANDARD.decode(&png).ok()?;
        if bytes.len() > DECISION_IMAGE_BYTES || !normalized(&bytes) {
            return None;
        }
        let limits = png::Limits {
            bytes: DECISION_IMAGE_PIXELS as usize * 4,
        };
        let mut decoder = png::Decoder::new_with_limits(&bytes[..], limits);
        decoder.ignore_checksums(false);
        let info = decoder.read_header_info().ok()?;
        let (w, h) = (info.width, info.height);
        if !(1..=DECISION_IMAGE_SIDE).contains(&w)
            || !(1..=DECISION_IMAGE_SIDE).contains(&h)
            || w * h > DECISION_IMAGE_PIXELS
            || info.color_type != png::ColorType::Rgba
            || info.bit_depth != png::BitDepth::Eight
            || info.interlaced
        {
            return None;
        }
        let mut reader = decoder.read_info().ok()?;
        let mut image = Image::empty((w, h));
        reader.next_frame(&mut image.bytes).ok()?;
        reader.finish().ok()?;
        Some(Self { png, image })
    }
}

/// The daemon writes only the header, pixels and end marker. Keep metadata,
/// animations and trailing bytes out of the terminal's decoder, too.
fn normalized(bytes: &[u8]) -> bool {
    let Some(mut chunks) = bytes.get(8..) else {
        return false;
    };
    while let [a, b, c, d, name @ ..] = chunks {
        let length = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
        let Some(rest) = name.get(8usize.saturating_add(length)..) else {
            return false;
        };
        match &name[..4] {
            b"IHDR" | b"IDAT" => chunks = rest,
            b"IEND" => return length == 0 && rest.is_empty(),
            _ => return false,
        }
    }
    false
}
