// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What was left over time, as a line over several rows, and what the forecast leaves of it.
//!
//! Rows scroll one by one, so each of them is a picture of its own. All of them follow the same
//! line, and each draws its part of it. Without pictures, the line is made of Braille dots.

use crate::grid::Safe;
use crate::pictures::{Image, SOLID};
use crate::theme::{Colors, Look, Paint, Paper};
use crate::view::{Cx, Line, Piece, Tone};
use std::ops::Range;
use std::sync::Arc;
use vapor_core::usage_outlook::curves::{ALL_AHEAD, DAY_AHEAD, DAY_BACK, WEEK_AHEAD, WEEK_BACK};
use vapor_proto::home::{Curve, Login, Refill, Secs};

/// How far a curve reaches before and after its last reading. All curves of a kind share this,
/// so that they compare at a glance.
type Reach = (Secs, Secs);
const WEEK: Reach = (WEEK_BACK, WEEK_AHEAD);
const DAY: Reach = (DAY_BACK, DAY_AHEAD);
const AHEAD: Reach = (0, WEEK_AHEAD);

/// Keep the usual scale unless a later refill needs the rest of the week.
fn ahead(curve: &Curve) -> Reach {
    let span = curve.step.saturating_mul(curve.ahead.len() as u64);
    if span > WEEK_AHEAD {
        (0, ALL_AHEAD)
    } else {
        AHEAD
    }
}

/// Only use rises that can be drawn, in time order. A delayed or malformed
/// point must not turn the line back on itself or appear in the caption.
pub(crate) fn refills(curve: &Curve) -> impl Iterator<Item = &Refill> {
    let span = curve.step.saturating_mul(curve.ahead.len() as u64);
    let end = curve.read.saturating_add(span.min(ALL_AHEAD));
    let mut last = curve.read;
    curve.refills.iter().filter(move |r| {
        if !(last..=end).contains(&r.at) || r.before >= r.after || r.after > 1_000 {
            return false;
        }
        last = r.at;
        true
    })
}

/// How much of the text's color each thing has.
const LINE: f32 = 1.0;
const FORECAST: f32 = 0.55;
const HAIR: f32 = 0.15;
const WASH: f32 = 0.075;

/// Where a curve stands, which says how heavy it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Form {
    /// One limit in the preview, between a line at empty and one at full.
    Large,
    /// All logins together. Only here nothing else says how much is left, so it has the words.
    All,
    /// The same in a single row, with the words before it.
    Row,
}

impl Form {
    /// The line, the dot at the last reading, and the clear ring around that, as parts of a
    /// row's height.
    const fn pen(self) -> [f32; 3] {
        match self {
            Self::Large => [0.1, 0.16, 0.24],
            Self::All => [0.11, 0.18, 0.265],
            Self::Row => [0.1, 0.15, 0.17],
        }
    }

    /// Thin lines from side to side, where this share is left.
    const fn lines(self) -> &'static [f32] {
        match self {
            Self::Large => &[0.0, 1.0],
            Self::All => &[0.0, 0.5, 1.0],
            Self::Row => &[0.0],
        }
    }

    /// Space above a full login and below an empty one, so that the dot fits.
    fn edge(self) -> f32 {
        let [line, _, ring] = self.pen();
        ring + line / 2.0
    }
}

/// One row of a curve.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Slice {
    pub cells: u16,
    row: u16,
    rows: u16,
    form: Form,
    reach: Reach,
    curve: Arc<Curve>,
}

/// What all logins have left together from now on, and under it the names of the days.
pub fn all(
    curve: &Curve,
    (cells, rows): (u16, u16),
    utc_offset: i32,
    refill: Option<Secs>,
) -> Vec<Piece> {
    let reach = ahead(curve);
    let mut pieces = slices(curve, Form::All, reach, (cells, rows));
    pieces.push(days(curve.read, reach, cells, utc_offset, refill));
    pieces
}

/// `100%` and a gap, so that a curve in one row keeps its place.
const WORDS: u16 = 5;
/// The fewest cells in which that row has room for the curve.
pub const LEAST: u16 = WORDS + 6;

/// The same in one row. The words in front say how much is left now, and a place that is too
/// narrow for the curve has only those.
pub fn row(curve: &Curve, cells: u16) -> Vec<Piece> {
    let Some(left) = curve.past.last() else {
        return Vec::new();
    };
    let tone = Tone::Remaining(rounded(*left));
    let words = percent(*left);
    match cells.checked_sub(WORDS) {
        Some(rest) if cells >= LEAST => {
            let words = format!("{words:<width$}", width = usize::from(WORDS));
            let words = Piece::new(tone, words);
            [
                vec![words],
                slices(curve, Form::Row, ahead(curve), (rest, 1)),
            ]
            .concat()
        }
        _ if words.len() <= cells.into() => vec![Piece::new(tone, words)],
        _ => Vec::new(),
    }
}

/// The limit of a login's week, as wide as the column and this many rows high. One more row has
/// the names of the days. There is nothing before the first reading.
pub fn week(login: &Login, rows: u16, cx: &Cx) -> Vec<Line> {
    let names = |read| days(read, WEEK, cx.width, cx.utc_offset, None);
    large(login.week.as_ref(), WEEK, rows, cx, names)
}

/// The same for its five-hour limit over the last day, with the hours below.
pub fn day(login: &Login, rows: u16, cx: &Cx) -> Vec<Line> {
    let names = |read| hours(read, cx.width, cx.utc_offset);
    large(login.day.as_ref(), DAY, rows, cx, names)
}

fn large(
    curve: Option<&Curve>,
    reach: Reach,
    rows: u16,
    cx: &Cx,
    names: impl Fn(Secs) -> Piece,
) -> Vec<Line> {
    let Some(curve) = curve else {
        return Vec::new();
    };
    let mut pieces = slices(curve, Form::Large, reach, (cx.width, rows));
    pieces.push(names(curve.read));
    let line = |piece| Line::new("", vec![piece]);
    pieces.into_iter().map(line).collect()
}

fn slices(curve: &Curve, form: Form, reach: Reach, (cells, rows): (u16, u16)) -> Vec<Piece> {
    let curve = Arc::new(curve.clone());
    let slice = |row| Slice {
        cells,
        row,
        rows,
        form,
        reach,
        curve: Arc::clone(&curve),
    };
    (0..rows).map(slice).map(Piece::Curve).collect()
}

// ---- Names under a curve ----

/// The days, each name in the middle of its day. One that begins now says so.
fn days(read: Secs, reach: Reach, cells: u16, utc_offset: i32, refill: Option<Secs>) -> Piece {
    // The first day of the clock was a Thursday.
    const NAMES: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let periods = (24 * 3_600, 12 * 3_600);
    axis(read, reach, periods, &NAMES, cells, utc_offset, refill)
}

fn hours(read: Secs, cells: u16, utc_offset: i32) -> Piece {
    const NAMES: [&str; 4] = ["3am", "9am", "3pm", "9pm"];
    axis(
        read,
        DAY,
        (6 * 3_600, 3 * 3_600),
        &NAMES,
        cells,
        utc_offset,
        None,
    )
}

/// Writes a name at one moment of each period. A name that has no room is left out.
fn axis(
    read: Secs,
    (back, ahead): Reach,
    (period, moment): (i64, i64),
    names: &[&str],
    cells: u16,
    utc_offset: i32,
    refill: Option<Secs>,
) -> Piece {
    let here = read.cast_signed() + i64::from(utc_offset);
    let named = refill.map(|at| (at.cast_signed() + i64::from(utc_offset)).div_euclid(period));
    let (back, ahead) = (back.cast_signed(), ahead.cast_signed());
    let mut words = String::new();
    if back == 0 && cells >= 3 {
        words.push_str("now");
    }
    let mut before_last = 0;
    for n in (here - back).div_euclid(period)..=(here + ahead).div_euclid(period) {
        let name = names[n.rem_euclid(names.len() as i64) as usize];
        let since = n * period + moment - (here - back);
        let middle = since as f32 / (back + ahead) as f32 * f32::from(cells);
        let mut from = (middle - name.len() as f32 / 2.0).round();
        let free = words.len() + usize::from(!words.is_empty());
        // Move a name one cell to clear "now" if it stays on the same day.
        if back == 0 && ahead == ALL_AHEAD as i64 && cells >= 27 && from + 1.0 == free as f32 {
            from += 1.0;
        }
        if from as usize + name.len() > usize::from(cells) {
            continue;
        }
        if from < free as f32 {
            // A narrow chart may have room for only one of two days.
            // Keep the day named in the caption, at its own position.
            if Some(n) != named || before_last == 0 || from <= before_last as f32 {
                continue;
            }
            words.truncate(before_last);
        }
        before_last = words.len();
        words.push_str(&" ".repeat(from as usize - words.len()));
        words.push_str(name);
    }
    Piece::new(Tone::Dim, words)
}

// ---- The line ----

/// How far right a point is, and how much is left there, both from 0 to 1.
type Point = (f32, f32);

impl Slice {
    /// The line up to the last reading, and the one after it. A rise is a reset, which takes no
    /// time, so it goes straight up. A curve that begins now has only the forecast, and that is
    /// its first line.
    fn paths(&self) -> [Vec<Point>; 2] {
        let Curve { past, ahead, .. } = &*self.curve;
        let (back, all) = (self.reach.0 as f32, (self.reach.0 + self.reach.1) as f32);
        let step = self.curve.step as f32;
        let path = |first: f32, left: &mut dyn Iterator<Item = &u16>| {
            let mut path: Vec<Point> = Vec::new();
            let mut refills = refills(&self.curve).peekable();
            for (n, left) in (0..=u16::MAX).zip(left) {
                let x = (back + (first + f32::from(n)) * step) / all;
                let left = f32::from((*left).min(1_000)) / 1_000.0;
                if !(0.0..=1.0).contains(&x) {
                    continue;
                }
                // A login can spend its refill before the next hourly point.
                // Both the picture and the dots need the rise at its own time.
                if self.begins_now() && n > 0 {
                    while let Some(rise) = refills.peek() {
                        let at = (rise.at - self.curve.read) as f32 / all;
                        if at > x {
                            break;
                        }
                        path.push((at, f32::from(rise.before) / 1_000.0));
                        path.push((at, f32::from(rise.after) / 1_000.0));
                        refills.next();
                    }
                }
                let before = path.last().map(|point| point.1);
                path.extend(before.filter(|before| *before < left).map(|b| (x, b)));
                path.push((x, left));
            }
            path
        };
        let first = 1.0 - past.len() as f32;
        let from = past
            .last()
            .filter(|_| !ahead.is_empty() || self.begins_now());
        let after = path(0.0, &mut from.into_iter().chain(ahead));
        if self.begins_now() {
            return [after, Vec::new()];
        }
        [path(first, &mut past.iter()), after]
    }

    const fn begins_now(&self) -> bool {
        self.reach.0 == 0
    }

    /// The row as a picture, for cells of this size.
    pub fn draw(&self, cell: (u16, u16), colors: Colors) -> Image {
        let (wide, high) = (f32::from(cell.0) * f32::from(self.cells), f32::from(cell.1));
        let [thick, dot, ring] = self.form.pen().map(|part| part * high);
        let thick = thick.max(1.0);
        let edge = self.form.edge() * high;
        let tall = high * f32::from(self.rows) - 2.0 * edge;
        // At the left edge, the dot needs its other half. A tiny picture has no room for that.
        let start = if self.begins_now() {
            dot.min(wide)
        } else {
            0.0
        };
        let spot = |(x, left): Point| (start + x * (wide - start), edge + (1.0 - left) * tall);
        let [past, ahead] = self.paths().map(|path| {
            let path = path.into_iter().map(spot);
            path.collect::<Vec<_>>()
        });
        let now = match self.begins_now() {
            true => past.first(),
            false => past.last(),
        };
        let mut sheet = Sheet {
            wide: wide as usize,
            high: usize::from(cell.1),
            above: high * f32::from(self.row),
            pixels: vec![0; wide as usize * usize::from(cell.1)],
            kept: (0..0, 0..0),
        };
        if let Some(end) = past.last() {
            let mut tops = vec![f32::INFINITY; sheet.wide];
            for pair in past.windows(2) {
                let [(x, y), (next, end)] = [pair[0], pair[1]];
                let cols = x.round() as usize..next.round() as usize;
                for (at, top) in cols.clone().zip(&mut tops[cols]) {
                    *top = y + (end - y) * (at as f32 + 0.5 - x) / (next - x);
                }
            }
            let (_, empty) = spot((0.0, 0.0));
            sheet.each((0.0, end.0), (0.0, empty), |x, y, old| {
                let under = tops.get(x as usize).is_some_and(|top| *top < y);
                if under { solid(WASH) } else { old }
            });
        }
        // The number stands in front of the lines.
        let mut after = 0.0;
        if let Some((at, words)) = self.label() {
            let cells = [usize::from(at), usize::from(at) + words.len()];
            let [from, to] = cells.map(|cells| cells * usize::from(cell.0));
            // As high as the digits, so that the line below or above them stays whole.
            let [top, end] = [0.15, 0.82].map(|share| (share * high).round() as usize);
            sheet.kept = (from..to, top..end);
            after = to as f32 + f32::from(cell.0) / 2.0;
        }
        let hair = (high / 18.0).round().max(1.0);
        for left in self.form.lines() {
            let top = (spot((0.0, *left)).1 - hair / 2.0).round();
            // Beside the number it begins after it. A bit before it would look like a minus.
            let beside = sheet.kept.1.contains(&((top - sheet.above) as usize));
            let from = if beside { after } else { 0.0 };
            sheet.each((from, wide), (top, top + hair), |_, _, old| {
                old.max(solid(HAIR))
            });
        }
        for pair in past.windows(2) {
            sheet.line(pair[0], pair[1], thick, LINE);
        }
        // The round ends of a dash fill a part of the gap.
        sheet.dashes(&ahead, (high * 0.1, high / 3.0), thick * 0.85);
        if let Some(now) = now {
            sheet.round(*now, ring, |old, cover| {
                (f32::from(old) * (1.0 - cover)).round() as u8
            });
            sheet.round(*now, dot, |old, cover| old.max(solid(LINE * cover)));
        }
        let size = (sheet.wide as u32, sheet.high as u32);
        // Sample the same scale in every slice, in coordinates of the whole
        // plot. Keep the grid and wash neutral. A reset crosses every hue.
        let mut palette = [colors.ink; 16];
        for (index, color) in (0..15).zip(&mut palette[1..]) {
            let y = sheet.above + high * index as f32 / 14.0;
            *color = colors.remaining(100.0 * (1.0 - (y - edge) / tall));
        }
        for (y, row) in sheet.pixels.chunks_mut(sheet.wide.max(1)).enumerate() {
            let index = 1 + ((y as f32 + 0.5) * 14.0 / high).round() as u8;
            for pixel in row {
                if *pixel > solid(HAIR) {
                    *pixel |= index << 4;
                }
            }
        }
        Image::indexed(size, palette, sheet.pixels)
    }

    /// The row in Braille dots: two beside each other in a cell, and four under each other. The
    /// forecast has every other dot. Every run of cells has its place, its text, and its look.
    pub fn cells(&self, paper: &Paper) -> Vec<(u16, Safe, Look)> {
        // Dots 1, 2, 3, and 7 are the left column of a cell, and 4, 5, 6, and 8 the right one.
        const DOTS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
        let (wide, tall) = (usize::from(self.cells) * 2, usize::from(self.rows) * 4);
        if wide == 0 {
            return Vec::new();
        }
        let mut cells = vec![[0_u8; 2]; usize::from(self.cells)];
        let mut levels = vec![0_u8; cells.len()];
        for (which, path) in self.paths().into_iter().enumerate() {
            let place = |(x, left): Point| (x * wide as f32, (1.0 - left) * tall as f32);
            let mut dot = |(x, y): (f32, f32)| {
                let (x, y) = ((x as usize).min(wide - 1), (y as usize).min(tall - 1));
                if y / 4 == usize::from(self.row) && (which == 0 || (x + y) % 2 == 0) {
                    cells[x / 2][which] |= DOTS[y % 4][x % 2];
                    levels[x / 2] = (100 * (tall - 1 - y) / (tall - 1)) as u8;
                }
            };
            for pair in path.windows(2) {
                let (from, to) = (place(pair[0]), place(pair[1]));
                let (dx, dy) = (to.0 - from.0, to.1 - from.1);
                let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as u16;
                for n in 0..=steps {
                    let part = f32::from(n) / f32::from(steps);
                    dot((from.0 + dx * part, from.1 + dy * part));
                }
            }
            if let Some(last) = path.last().filter(|_| which == 0) {
                dot(place(*last));
            }
        }
        let looks = [Tone::Text, Tone::Dim].map(|tone| paper.look(tone));
        let mut runs: Vec<(u16, String, Look)> = Vec::new();
        for (at, [past, ahead]) in (0_u16..).zip(cells) {
            let mut look = looks[usize::from(past == 0)];
            if past | ahead != 0 {
                let color = paper.look(Tone::Remaining(levels[usize::from(at)]));
                if matches!(color.ink, Some(Paint::Rgb(_))) {
                    look = Look {
                        faint: past == 0,
                        ..color
                    };
                }
            }
            let glyph = match past | ahead {
                0 => ' ',
                dots => char::from_u32(0x2800 + u32::from(dots)).unwrap_or(' '),
            };
            match runs.last_mut() {
                Some((_, text, last)) if *last == look || glyph == ' ' => text.push(glyph),
                _ => runs.push((at, glyph.into(), look)),
            }
        }
        let run = |(at, text, look): (u16, String, Look)| (at, Safe::new(&text), look);
        runs.into_iter().map(run).collect()
    }

    /// What is left at the last reading, and the cell in which these words begin. They stand
    /// above the line, because it goes down from there.
    pub fn label(&self) -> Option<(u16, String)> {
        let left = *self.curve.past.last().filter(|_| self.form == Form::All)?;
        let edge = self.form.edge();
        let tall = f32::from(self.rows) - 2.0 * edge;
        let middle = edge + (1.0 - f32::from(left.min(1_000)) / 1_000.0) * tall;
        // The words need most of a row between their middle and the line.
        let row = if middle >= 0.9 {
            middle - 0.9
        } else {
            middle + 0.9
        };
        let (back, ahead) = (self.reach.0 as f32, self.reach.1 as f32);
        let at = (back / (back + ahead) * f32::from(self.cells)).round() as u16 + 1;
        let words = percent(left);
        let fits = usize::from(at) + words.len() <= usize::from(self.cells);
        (fits && row as u16 == self.row).then_some((at, words))
    }

    pub(crate) fn label_tone(&self) -> Tone {
        let left = self.curve.past.last().copied().unwrap_or(0);
        Tone::Remaining(rounded(left))
    }

    /// For a host that shows only text. The words around a curve say the same.
    pub fn text(&self) -> String {
        let says = self.row == 0 && self.form != Form::Row;
        let left = self.curve.past.last().filter(|_| says);
        left.map_or_else(String::new, |left| format!("[~{}]", percent(*left)))
    }
}

/// `0%` says that nothing is left, so a rest below one percent shows as 1%.
fn percent(tenths: u16) -> String {
    format!("{}%", rounded(tenths))
}

fn rounded(tenths: u16) -> u8 {
    ((tenths.min(1_000) + 5) / 10).max(u16::from(tenths > 0)) as u8
}

/// How solid the ink is, in the steps that a picture has.
fn solid(share: f32) -> u8 {
    (share * f32::from(SOLID)).round() as u8
}

/// The pixels of one row. Places are counted from the top of the whole curve.
struct Sheet {
    wide: usize,
    high: usize,
    above: f32,
    pixels: Vec<u8>,
    /// Columns and rows that stay as they are.
    kept: (Range<usize>, Range<usize>),
}

impl Sheet {
    /// Changes the pixels from one column to another and from one row to another. Each comes
    /// with the place of its center.
    fn each(
        &mut self,
        (left, right): (f32, f32),
        (top, end): (f32, f32),
        change: impl Fn(f32, f32, u8) -> u8,
    ) {
        let within = |from: f32, to: f32, most: usize| {
            (from.floor().max(0.0) as usize).min(most)..(to.ceil().max(0.0) as usize).min(most)
        };
        let cols = within(left, right, self.wide);
        for y in within(top - self.above, end - self.above, self.high) {
            let row = &mut self.pixels[y * self.wide..][cols.clone()];
            let center = y as f32 + 0.5 + self.above;
            let kept = self.kept.1.contains(&y);
            for (x, pixel) in cols.clone().zip(row) {
                if !(kept && self.kept.0.contains(&x)) {
                    *pixel = change(x as f32 + 0.5, center, *pixel);
                }
            }
        }
    }

    /// A straight line with round ends.
    fn line(&mut self, from: (f32, f32), to: (f32, f32), thick: f32, ink: f32) {
        let far = (thick + 1.0) / 2.0;
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let long = (dx * dx + dy * dy).max(f32::EPSILON);
        let around = |a: f32, b: f32| (a.min(b) - far, a.max(b) + far);
        let (cols, rows) = (around(from.0, to.0), around(from.1, to.1));
        self.each(cols, rows, |x, y, old| {
            let (x, y) = (x - from.0, y - from.1);
            let along = ((x * dx + y * dy) / long).clamp(0.0, 1.0);
            let (x, y) = (x - along * dx, y - along * dy);
            let cover = (far - (x * x + y * y).sqrt()).clamp(0.0, 1.0);
            old.max(solid(ink * cover))
        });
    }

    /// The forecast along these points, in dashes of this length that repeat after a while.
    fn dashes(&mut self, path: &[(f32, f32)], (dash, after): (f32, f32), thick: f32) {
        // Where this piece of the line stands in the pattern.
        let mut phase = 0.0;
        for pair in path.windows(2) {
            let [from, to] = [pair[0], pair[1]];
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let long = (dx * dx + dy * dy).sqrt();
            let point = |at: f32| (from.0 + dx * at / long, from.1 + dy * at / long);
            let mut at = 0.0;
            while at < long {
                let on = phase < dash;
                let rest = if on { dash - phase } else { after - phase };
                let end = (at + rest.max(0.01)).min(long);
                if on {
                    self.line(point(at), point(end), thick, FORECAST);
                }
                phase = (phase + end - at) % after;
                at = end;
            }
        }
    }

    /// Changes the pixels of a circle. Each comes with how much of it is inside.
    fn round(&mut self, at: (f32, f32), radius: f32, change: impl Fn(u8, f32) -> u8) {
        let far = radius + 0.5;
        let around = |middle: f32| (middle - far, middle + far);
        self.each(around(at.0), around(at.1), |x, y, old| {
            let (x, y) = (x - at.0, y - at.1);
            change(old, (far - (x * x + y * y).sqrt()).clamp(0.0, 1.0))
        });
    }
}

#[cfg(test)]
#[path = "curve_tests.rs"]
mod tests;
