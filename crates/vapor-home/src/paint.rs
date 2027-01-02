// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Draws a frame: the cells, the pictures, and the text cursor.

use crate::bar;
use crate::grid::{Grid, Safe};
use crate::layout::{Frame, Row, Spot, What, is_pill};
use crate::motion::{self, Cue, Film};
use crate::pictures::{self, Album, Picture, Shown};
use crate::theme::{ACCENT, Look, MARKED, Paint, Paper, Rgb, SHOWN, Theme};
use crate::view::{CellWidth, FIELD, Form, Ground, Mark, Tone, Which, letters};
use std::fmt::Write;
use vapor_os::terminal::Size;

/// The sign of something that works. It turns, and its look stays the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sign {
    at: (u16, u16),
    tone: Tone,
}

impl Sign {
    fn turn(self, grid: &mut Grid, step: usize) -> bool {
        let y = self.at.1;
        let sign = match self.tone {
            Tone::Spin(spinner) => spinner.frame(step, y),
            _ => motion::sign(step, y),
        };
        grid.turn(self.at, sign)
    }
}

/// A light behind words, in grays. It never touches the words themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Light {
    /// What it answers once. Without that, the words tell about work that goes on, and the light
    /// that crosses the screen passes behind them.
    cue: Option<Cue>,
    papers: [Option<Paint>; 4],
    start: (u16, u16),
    width: u16,
    /// Each is one whole letter.
    letters: Vec<std::ops::Range<u16>>,
}

impl Light {
    fn draw(&self, grid: &mut Grid, step: usize, ms: u64, changed: &mut impl FnMut((u16, u16))) {
        let (x, y) = self.start;
        for range in &self.letters {
            let level = match self.cue {
                Some(cue) => cue.level(ms, range.start, self.width),
                None => motion::passing(step, (x + range.start, y)),
            };
            for offset in range.clone() {
                let at = (x + offset, y);
                if grid.shade(at, self.papers[level]) && offset == range.start {
                    changed(at);
                }
            }
        }
    }

    fn new(cue: Option<Cue>, spot: &Spot, row: &Row, paper: &Paper) -> Option<Self> {
        let What::Words(text, tone) = &spot.what else {
            return None;
        };
        let chosen = row.which == Which::Sessions && row.marked;
        let most = match (cue, tone) {
            // The sign of a landing is one cell. It would only blink.
            (None, Tone::Flow) if spot.width > 1 => spot.width,
            (Some(Cue::Request(_)), Tone::Pulse) if row.which == Which::Queue => Cue::WIDTH,
            (Some(Cue::Output { .. }), Tone::Title) if chosen => Cue::WIDTH,
            (Some(Cue::Review(_)), Tone::Good)
                if chosen && matches!(text.as_str().trim(), "○" | "✓") =>
            {
                Cue::WIDTH
            }
            _ => return None,
        };
        let papers = paper.light(paper.look(*tone))?;
        let limit = most
            .min(spot.width)
            .min(row.margins.end().saturating_sub(spot.x));
        let mut width = 0;
        let mut spans = Vec::new();
        for (letter, size) in letters(text.as_str()) {
            if size > usize::from(limit - width) {
                break;
            }
            if size > 0 {
                let end = width + size as u16;
                // The incremental writer cannot repair a terminal that expands a
                // multi-codepoint cluster. Leave the whole cluster on its original paper.
                // Selected letters have a paper of their own, and the light goes around them.
                let at = spot.x + width;
                let selected = row.selected.iter().any(|cells| cells.contains(&at));
                if letter.chars().nth(1).is_none() && !selected {
                    spans.push(width..end);
                }
                width = end;
            }
        }
        (!spans.is_empty()).then_some(Self {
            cue,
            papers,
            start: (spot.x, row.y),
            width,
            letters: spans,
        })
    }
}

/// Everything on screen, before it becomes bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canvas {
    pub grid: Grid,
    pub pictures: Vec<Shown>,
    pub cursor: Option<(u16, u16)>,
    /// The cells with the sign of something that works.
    works: Vec<Sign>,
    lights: Vec<Light>,
}

impl Canvas {
    pub fn new(frame: &Frame, rows: u16, theme: &Theme) -> Self {
        Self::with_cue(frame, rows, theme, None)
    }

    fn with_cue(frame: &Frame, rows: u16, theme: &Theme, mut cue: Option<Cue>) -> Self {
        let mut canvas = Self {
            grid: Grid::new(frame.cols, rows),
            pictures: Vec::new(),
            cursor: None,
            works: Vec::new(),
            lights: Vec::new(),
        };
        let papers = Papers::new(theme);
        let line = papers.own().line();
        // The text field that somebody types in has the cursor, and its sign on the first row.
        let typed = frame.rows.iter().position(|row| row.cursor.is_some());
        canvas.cursor = typed.and_then(|i| {
            let row = &frame.rows[i];
            let shows = row.selected.is_none();
            Some((row.cursor.filter(|_| shows)?, row.y))
        });
        let field = typed.map(|i| {
            let mut rows = frame.rows.iter();
            let first =
                rows.position(|row| row.edge == Some(FIELD) && row.item() == frame.rows[i].item());
            first.unwrap_or(i)
        });
        for (i, (row, lit)) in frame.rows.iter().zip(frame.lit()).enumerate() {
            let y = row.y;
            let (own, ground) = papers.of(row, lit);
            if row.form == Form::Rule {
                let line = if row.lit { papers.own().mark() } else { line };
                canvas.rule(row, line);
            }
            if let Some(look) = own.fill() {
                canvas.grid.fill(row.margins.across(), y, look);
            }
            if let Some(look) = ground.and_then(Paper::fill) {
                canvas.grid.fill(row.on_ground(), y, look);
            }
            let sign = match row.edge {
                _ if row.form != Form::Row => None,
                _ if field == Some(i) => Some((FIELD, own.mark())),
                Some(FIELD) => Some((FIELD, own.look(Tone::Dim))),
                _ if row.marked && row.cursor.is_none() => Some(('▸', own.mark())),
                edge => edge.map(|sign| (sign, own.line())),
            };
            if let Some((sign, look)) = sign {
                let (x, sign) = (row.margins.mark(), Safe::new(&sign.to_string()));
                canvas.grid.put_in(x..x + 1, y, &sign, look);
            }
            for spot in &row.spots {
                let paper = ground.unwrap_or(own);
                canvas.put(spot, row, paper);
                // A cue lights one place. The highlight already stands out, so nothing else
                // passes there.
                if cue.is_some()
                    && let Some(light) = Light::new(cue, spot, row, paper)
                {
                    canvas.lights.push(light);
                    cue = None;
                } else if !lit {
                    canvas.lights.extend(Light::new(None, spot, row, paper));
                }
            }
            canvas.select(row, &papers.selection);
        }
        pictures::Preview::align(&mut canvas.pictures);
        for (x, rows) in &frame.thumbs {
            for y in rows.clone() {
                canvas.grid.thumb(*x, y, line);
            }
        }
        canvas
    }

    /// Selected cells keep their letters and get another ground, also behind a line's end.
    fn select(&mut self, row: &Row, paper: &Paper) {
        for x in row.selected.iter().flat_map(Clone::clone) {
            let here = |spot: &&Spot| (spot.x..spot.x.saturating_add(spot.width)).contains(&x);
            let tone = row
                .spots
                .iter()
                .find(here)
                .and_then(|spot| match spot.what {
                    What::Words(_, tone) => Some(tone),
                    _ => None,
                });
            self.grid.dress((x, row.y), paper.selected(tone));
        }
    }

    /// Moves the sign of everything that works on to this step.
    pub fn turn(&mut self, step: usize) {
        self.advance(step, 0, |_| {});
    }

    fn advance(&mut self, step: usize, ms: u64, mut changed: impl FnMut((u16, u16))) {
        for light in &self.lights {
            light.draw(&mut self.grid, step, ms, &mut changed);
        }
        // The last frame of a cue has restored the paper, so nothing has to wake up for it.
        let goes_on = |light: &Light| light.cue.is_none_or(|cue| cue.active(ms));
        self.lights.retain(goes_on);
        for sign in &self.works {
            if sign.turn(&mut self.grid, step) {
                changed(sign.at);
            }
        }
    }

    /// The line through a heading leaves a space around its words.
    fn rule(&mut self, row: &Row, look: Look) {
        let across = row.margins.across();
        let line = if row.lit { "━" } else { "─" }.repeat(across.len());
        self.grid
            .put_in(across.clone(), row.y, &Safe::new(&line), look);
        for spot in row.spots.iter().filter(|spot| spot.width > 0) {
            let from = spot.x.saturating_sub(1).max(across.start);
            let to = (spot.x + spot.width + 1).min(across.end);
            let space = Safe::new(&" ".repeat(usize::from(to.saturating_sub(from))));
            self.grid.put_in(from..to, row.y, &space, Look::default());
        }
    }

    fn put(&mut self, spot: &Spot, row: &Row, paper: &Paper) {
        let y = row.y;
        let art = paper.art();
        let end = spot.x.saturating_add(spot.width).min(row.margins.end());
        let mut put = |offset: u16, text: &Safe, look| {
            self.grid
                .put_in(spot.x.saturating_add(offset)..end, y, text, look);
        };
        let mut show = |x: u16, picture: Picture| {
            if x >= row.margins.from && picture.cells() <= row.margins.end().saturating_sub(x) {
                self.pictures.push(Shown { x, y, picture });
            }
        };
        let look = |tone: Tone| {
            let mut look = paper.look(tone);
            if matches!(row.form, Form::Rule | Form::Title) {
                // Only the heading above the highlight stands out.
                match tone {
                    Tone::Name | Tone::Title if row.lit => look.bold = true,
                    Tone::Name | Tone::Title if !row.lit => {
                        look = paper.look(Tone::Dim);
                    }
                    _ => {}
                }
            }
            look
        };
        match (&spot.what, art) {
            (What::Words(text, tone), art) => {
                let look = look(*tone);
                if *tone == Tone::Name {
                    put(0, &Safe::new(&text.as_str().to_uppercase()), look);
                } else {
                    put(0, text, look);
                }
                let word = text.as_str().trim_start();
                if matches!(tone, Tone::Working | Tone::Spin(_)) && word.trim_end() == "●" {
                    let before = &text.as_str()[..text.as_str().len() - word.len()];
                    let x = spot.x.saturating_add(before.width() as u16);
                    if x < end {
                        self.works.push(Sign {
                            at: (x, y),
                            tone: *tone,
                        });
                    }
                }
                if art.is_none() {
                    return;
                }
                if *tone == Tone::On
                    && let Some(Paint::Rgb(color)) = look.paper
                    && is_pill(text.as_str())
                    && spot.width > 2
                {
                    // Round ends take the place of the space on both sides.
                    for (offset, right) in [(0, false), (spot.width - 1, true)] {
                        put(offset, &Safe::new(" "), paper.plain());
                        show(spot.x + offset, Picture::Cap { right, color });
                    }
                }
            }
            (What::Bar { left, tone }, Some(colors)) if spot.width > 0 => {
                let bar = bar::picture(*left, *tone, spot.width, paper, colors);
                show(spot.x, bar);
            }
            (What::Bar { left, tone }, _) => {
                for (x, text, look) in bar::cells(*left, *tone, spot.width, paper) {
                    put(x, &text, look);
                }
            }
            (What::Curve(slice), art) => {
                if let Some(colors) = art.filter(|_| spot.width > 0) {
                    show(
                        spot.x,
                        Picture::Curve {
                            slice: slice.clone(),
                            colors,
                        },
                    );
                } else {
                    for (x, text, look) in slice.cells(paper) {
                        put(x, &text, look);
                    }
                }
                if let Some((x, words)) = slice.label() {
                    let look = paper.look(slice.label_tone());
                    put(x, &Safe::new(&words), look);
                }
            }
            (What::Preview(preview), art) => {
                if art.is_none() || spot.width == 0 {
                    return;
                }
                // [queue.show-all] A short pane may show only part of the panel.
                // Fit the whole image inside its contiguous visible rows, never
                // over the next label, the prompt, or the footer.
                for above in self.pictures.iter_mut().rev() {
                    if above.x == spot.x
                        && let Picture::Preview {
                            preview: image,
                            cells,
                            rows,
                        } = &mut above.picture
                        && *image == *preview
                        && *cells == spot.width
                        && above.y.checked_add(*rows) == Some(y)
                    {
                        *rows = rows.saturating_add(1);
                        return;
                    }
                }
                self.pictures.push(Shown {
                    x: spot.x,
                    y,
                    picture: Picture::Preview {
                        preview: preview.clone(),
                        cells: spot.width,
                        rows: 1,
                    },
                });
            }
            (What::Mark(mark), art) => {
                let look = look(match mark {
                    Mark::Vapor => Tone::Title,
                    Mark::Client(_) => Tone::Dim,
                });
                if let Some(colors) = art {
                    let color = match look.ink {
                        Some(Paint::Rgb(color)) => color,
                        _ => colors.ink,
                    };
                    let picture = Picture::Mark { mark: *mark, color };
                    let beside = (picture.cells() - mark.cells()) / 2;
                    show(spot.x.saturating_sub(beside), picture);
                } else if *mark == Mark::Vapor {
                    put(0, &Safe::new(Mark::SIGN), look);
                }
            }
            (What::Switch { on, tone }, art) => {
                if let Some(colors) = art {
                    let active = match paper.look(*tone).ink {
                        Some(Paint::Rgb(color)) => color,
                        _ => colors.accent(),
                    };
                    let track = if *on { active } else { colors.shade(0.24) };
                    let rim = if *on {
                        active.toward(Rgb([0, 0, 0]), 0.18)
                    } else {
                        colors.shade(0.42)
                    };
                    show(
                        spot.x,
                        Picture::Switch {
                            on: *on,
                            track,
                            knob: Rgb([252, 252, 252]),
                            rim,
                        },
                    );
                } else {
                    let (glyph, look) = if *on {
                        ("[─●]", paper.look(*tone))
                    } else {
                        ("[○─]", paper.look(Tone::Dim))
                    };
                    put(0, &Safe::new(glyph), look);
                }
            }
            (What::Keycap(label), art) => {
                if let Some(colors) = art.filter(|_| spot.width > 0) {
                    show(
                        spot.x,
                        Picture::Keycap {
                            cells: spot.width,
                            fill: colors.shade(0.14),
                            edge: colors.shade(0.38),
                            lip: colors.shade(0.26),
                        },
                    );
                    put(
                        0,
                        &Safe::new(&format!(" {} ", label.as_str())),
                        paper.plain(),
                    );
                } else {
                    put(
                        0,
                        &Safe::new(&format!("[{}]", label.as_str())),
                        paper.look(Tone::Text),
                    );
                }
            }
        }
    }
}

/// What rows stand on.
struct Papers {
    heading: Paper,
    selection: Paper,
    /// Each ground as it is, under the pointer, and under the highlight.
    grounds: [[Paper; 3]; 3],
}

impl Papers {
    fn new(theme: &Theme) -> Self {
        let shades = |ground| [0.0, SHOWN, MARKED].map(|more| theme.ground(ground, more));
        Self {
            heading: theme.heading(),
            selection: theme.selection(),
            grounds: [Ground::None, Ground::Soft, Ground::Alarm].map(shades),
        }
    }

    /// The terminal's own background.
    const fn own(&self) -> &Paper {
        &self.grounds[0][0]
    }

    /// Every row in a tile shares its ground, including its title and marks.
    /// A preview can have a separate ground behind a block of activity.
    fn of(&self, row: &Row, lit: bool) -> (&Paper, Option<&Paper>) {
        let ground = &self.grounds[row.ground as usize];
        let shade = if lit { 2 } else { usize::from(row.shown) };
        match row.form {
            Form::Title if row.lit => (&self.heading, None),
            Form::Row if row.region == crate::layout::Region::Tiles => (&ground[shade], None),
            Form::Row => {
                let brings = row.ground != Ground::None;
                (&self.grounds[0][shade], brings.then_some(&ground[0]))
            }
            _ => (self.own(), None),
        }
    }
}

/// Knows what the terminal shows, and sends only what differs.
#[derive(Debug)]
pub struct Painter {
    pub theme: Theme,
    shown: Option<Canvas>,
    size: (u16, u16),
    /// Pixels in a cell, from left to right and from top to bottom.
    cell: (u16, u16),
    album: Album,
    /// The film that was played last, and when it has faded.
    film: Option<(u32, u64)>,
    /// How far the signs of what works have come, and when they took that step.
    step: usize,
    stepped: u64,
    /// The person works somewhere else, so these signs go slower.
    pub elsewhere: bool,
}

impl Painter {
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            shown: None,
            size: (0, 0),
            cell: pictures::CELL,
            album: Album::default(),
            film: None,
            step: 0,
            stepped: 0,
            elsewhere: false,
        }
    }

    /// A brief shrink can erase cells even when the terminal reports its old size again.
    pub fn resize(&mut self, size: Size) {
        let pixels = |all: u16, cells: u16| all.checked_div(cells).filter(|n| *n > 1);
        let cell = pixels(size.width, size.cols).zip(pixels(size.height, size.rows));
        self.cell = cell.unwrap_or(pictures::CELL);
        self.forget();
    }

    /// Something else drew on the terminal, so the next frame starts from an empty screen.
    pub fn forget(&mut self) {
        self.shown = None;
    }

    /// An empty screen, and the bytes that make it one.
    fn wipe(&mut self, (cols, rows): (u16, u16), out: &mut String) -> Canvas {
        out.push_str("\x1b[0m\x1b[2J\x1b[?25l");
        if let Some(Paint::Rgb(Rgb([r, g, b]))) = self.theme.paper().mark().ink {
            let _ = write!(out, "\x1b]12;#{r:02x}{g:02x}{b:02x}\x07");
        }
        self.clear_pictures(out);
        Canvas {
            grid: Grid::new(cols, rows),
            pictures: Vec::new(),
            cursor: None,
            works: Vec::new(),
            lights: Vec::new(),
        }
    }

    fn clear_pictures(&mut self, out: &mut String) {
        self.album.clear(out);
        if let Some((id, _)) = self.film.take() {
            pictures::drop_image(out, id);
        }
    }

    /// The last bytes before the screen goes. They remove the pictures.
    pub fn close(&mut self) -> String {
        let mut out = String::new();
        self.clear_pictures(&mut out);
        out
    }

    /// A ring that leaves the text cursor, for a session that has just started.
    pub fn ripple(&mut self, ms: u64) -> String {
        let Some((x, y)) = self.shown.as_ref().and_then(|c| c.cursor) else {
            return String::new();
        };
        // A cell is about twice as high as it is wide.
        let reach = (motion::REACH, motion::REACH / 2);
        let from = (x.saturating_sub(reach.0), y.saturating_sub(reach.1));
        let area = (
            (x + reach.0).min(self.size.0) - from.0,
            (y + reach.1).min(self.size.1) - from.1,
        );
        let start = (x - from.0, y - from.1);
        self.play(from, area, ms, || motion::ripple(ACCENT, area, start))
    }

    /// A light behind the words in these cells, because they have just changed.
    pub fn flash(&mut self, from: (u16, u16), cells: u16, ms: u64) -> String {
        self.play(from, (cells, 1), ms, || motion::flash(ACCENT, cells))
    }

    /// The terminal plays a film once by itself, over the frame that was drawn last. Where it
    /// shows no pictures, or nothing may move, there is none.
    fn play(
        &mut self,
        from: (u16, u16),
        area: (u16, u16),
        ms: u64,
        film: impl FnOnce() -> Film,
    ) -> String {
        let mut out = String::new();
        let shown = self.shown.as_ref().filter(|_| self.theme.motion);
        let (Some(shown), Some(_)) = (shown, self.theme.paper().art()) else {
            return out;
        };
        let cursor = shown.cursor;
        if let Some((id, _)) = self.film.take() {
            pictures::drop_image(&mut out, id);
        }
        let film = film();
        let (id, copy) = (self.album.number(), self.album.number());
        motion::play(&mut out, id, &film);
        pictures::place(&mut out, (id, copy), from, area);
        self.film = Some((id, ms + film.long()));
        if let Some((x, y)) = cursor {
            let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
        }
        together(&out)
    }

    /// When the signs of what works take their next step. While nothing works, nobody has to wake
    /// up for them.
    pub fn wake_at(&self) -> Option<u64> {
        let works = self
            .shown
            .as_ref()
            .is_some_and(|c| !c.works.is_empty() || !c.lights.is_empty());
        let long = if self.elsewhere {
            motion::SLOW
        } else {
            motion::STEP
        };
        (works && self.theme.moves()).then(|| self.stepped + long)
    }

    fn goes_on(&mut self, ms: u64) -> bool {
        let due = self.wake_at().is_some_and(|at| ms >= at);
        if due {
            self.step += 1;
            self.stepped = ms;
        }
        due
    }

    /// The bytes for the next step of these signs, and for nothing else on the screen. Nothing is
    /// laid out or compared for it, because this happens several times a second.
    pub fn step(&mut self, ms: u64) -> String {
        let mut out = String::new();
        if !self.goes_on(ms) {
            return out;
        }
        if let Some(shown) = &mut self.shown {
            let mut changed = Vec::new();
            shown.advance(self.step, ms, |at| changed.push(at));
            if changed.is_empty() {
                return out;
            }
            shown.grid.only(&changed, &mut out);
            if let Some((x, y)) = shown.cursor {
                let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
            }
        }
        together(&out)
    }

    /// The bytes that turn what the terminal shows into this frame. There are none when
    /// nothing changed.
    pub fn draw(&mut self, frame: &Frame, rows: u16, ms: u64) -> String {
        self.draw_with(frame, rows, ms, None)
    }

    pub(crate) fn draw_with(
        &mut self,
        frame: &Frame,
        rows: u16,
        ms: u64,
        cue: Option<Cue>,
    ) -> String {
        self.goes_on(ms);
        let size = (frame.cols, rows);
        let mut new = Canvas::with_cue(frame, rows, &self.theme, cue);
        if self.elsewhere {
            // At the edge of someone's view, only the signs turn.
            new.lights.clear();
        }
        if self.theme.moves() {
            new.advance(self.step, ms, |_| {});
        }
        let mut out = String::new();
        let old = match self.shown.take() {
            Some(old) if self.size == size => old,
            _ => self.wipe(size, &mut out),
        };
        new.grid.changes(&old.grid, &mut out);
        if new.pictures != old.pictures {
            self.album.changes(&new.pictures, self.cell, &mut out);
        }
        // A film that has faded can't be seen, so it goes when something else changes.
        if let Some((id, end)) = self.film
            && (!self.theme.moves() || (ms >= end && !out.is_empty()))
        {
            pictures::drop_image(&mut out, id);
            self.film = None;
        }
        match (old.cursor, new.cursor) {
            (Some(_), None) => out.push_str("\x1b[?25l"),
            // Every write moves the cursor, so it goes back after each of them.
            (before, Some((x, y))) if before != new.cursor || !out.is_empty() => {
                let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
                if before.is_none() {
                    out.push_str("\x1b[?25h");
                }
            }
            _ => {}
        }
        self.shown = Some(new);
        self.size = size;
        if out.is_empty() {
            return out;
        }
        together(&out)
    }
}

/// The guard also has to finish a frame when a signal interrupts its write.
pub(crate) const END_FRAME: &str = "\x1b[?2026l";

/// The terminal shows everything between these two at once.
fn together(bytes: &str) -> String {
    format!("\x1b[?2026h{bytes}{END_FRAME}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Region, Scroll, Stack};
    use crate::pictures::tests::Wall;
    use crate::theme::{Colors, Depth};
    use crate::view::{Line, Piece, Which};
    use vapor_proto::home::Client;

    fn theme() -> Theme {
        Theme {
            colors: Some(Colors {
                ink: Rgb([20; 3]),
                paper: Rgb([255; 3]),
            }),
            ..Theme::default()
        }
    }

    fn frame(prompt: &str, focused: bool) -> Frame {
        let field = Line {
            marked: focused,
            cursor: focused.then_some(3),
            ..Line::new("prompt", vec![Piece::new(Tone::Text, prompt)])
        };
        let row = Line {
            marked: !focused,
            ..Line::new("s", vec![Piece::new(Tone::Title, "9 working")])
        };
        Stack {
            head: vec![field],
            parts: vec![(Which::Sessions, vec![row])],
            ..Stack::default()
        }
        .place(30, 6, &mut Scroll::default())
    }

    #[test]
    fn a_session_title_and_its_tap_end_in_the_same_column() {
        use crate::columns::Columns;
        use crate::targets::hit;

        for cols in [40, 60, 80, 100] {
            let main = Columns::of(cols).main;
            for word in [
                "لا",
                "א\u{200d}ל",
                "น้ำ",
                "नमस्ते",
                "👍🏽",
                "👩🏽‍🚀",
                "🇧🇷",
                "e\u{301}",
            ] {
                // Thirty lam-alef pairs used to spill into the preview at 100 columns.
                let title = word.repeat(if cols == 100 && word == "لا" {
                    30
                } else {
                    80
                });
                // A search match has its own run of cells in the grid.
                let piece = Piece::tap(Tone::Match, title, "open");
                let line = Line::new("session", vec![piece]);
                let mut frame = Stack {
                    parts: vec![(Which::Sessions, vec![line])],
                    ..Stack::default()
                }
                .place_in(main, 8, &mut Scroll::default());
                frame.cols = cols;
                let row = frame.rows.iter().find(|r| r.key == "session").unwrap();
                let spot = &row.spots[0];
                let What::Words(text, _) = &spot.what else {
                    unreachable!()
                };
                let canvas = Canvas::new(&frame, 8, &theme());
                let title = canvas
                    .grid
                    .runs()
                    .into_iter()
                    .find(|run| run.y == row.y && run.x == spot.x)
                    .unwrap();
                assert!(title.text.ends_with('…'), "{cols} {word}");
                assert_eq!(title.text, text.as_str());
                assert_eq!(title.width, spot.width);
                let end = title.x + title.width;
                assert!(end <= main.left + main.width);
                assert_eq!(hit(&frame, end - 1, row.y).unwrap().tap.0, "open");
                assert!(hit(&frame, main.end(), row.y).is_none());
            }
        }
    }

    #[test]
    fn a_spot_stops_before_a_wide_letter_that_would_cross_its_edge() {
        let mut frame = frame("ab👍🏽next", false);
        frame.rows[1].spots[0].width = 3;
        let canvas = Canvas::new(&frame, 6, &theme());
        assert_eq!(canvas.grid.text().lines().nth(1), Some("  ab"));
    }

    #[test]
    fn a_letter_costs_a_few_bytes_and_nothing_costs_none() {
        let mut painter = Painter::new(theme());
        let first = painter.draw(&frame("Fix", true), 6, 0);
        assert!(first.contains("\x1b[2J"));
        assert_eq!(painter.draw(&frame("Fix", true), 6, 0), "");
        let next = painter.draw(&frame("Fixe", true), 6, 0);
        assert_eq!(next, "\x1b[?2026h\x1b[2;6He\x1b[2;6H\x1b[?2026l");
    }

    // [screen.tap]
    #[test]
    fn every_ground_gets_stronger_under_the_pointer_and_more_so_under_the_highlight() {
        use crate::theme::Paint;

        // How far a tile is from the background, and how red it is.
        let shade = |ground, shown, marked| {
            let mut frame = frame("Fix", false);
            let tile = frame.rows.iter_mut().find(|r| r.key == "s").unwrap();
            tile.region = Region::Tiles;
            tile.ground = ground;
            (tile.shown, tile.marked) = (shown, marked);
            let cells = tile.margins.across();
            let canvas = Canvas::new(&frame, 6, &theme());
            let title = canvas
                .grid
                .runs()
                .into_iter()
                .find(|run| run.text.contains("9 working"))
                .unwrap();
            let Some(Paint::Rgb(Rgb([r, g, b]))) = title.look.paper else {
                return (0, 0);
            };
            for x in cells {
                let run = canvas
                    .grid
                    .runs()
                    .into_iter()
                    .find(|run| run.y == title.y && (run.x..run.x + run.width).contains(&x))
                    .unwrap();
                assert_eq!(run.look.paper, title.look.paper);
            }
            let paper = theme().shades().unwrap().paper;
            (b.abs_diff(paper.0[2]), r.saturating_sub(g))
        };
        for ground in [Ground::None, Ground::Soft, Ground::Alarm] {
            let [rest, shown, marked] = [(false, false), (true, false), (true, true)]
                .map(|(shown, marked)| shade(ground, shown, marked));
            if ground == Ground::Alarm {
                assert!(0 < rest.1 && rest.1 < shown.1 && shown.1 < marked.1);
            } else {
                assert!(rest.0 < shown.0 && shown.0 < marked.0, "{ground:?}");
                assert_eq!([rest.1, shown.1, marked.1], [0; 3]);
            }
        }
    }

    // [usage.login] An inactive heading mutes its name, while important
    // readings keep their contrast.
    #[test]
    fn an_unfocused_heading_keeps_the_reading_in_the_text_color() {
        let mut heading = Line::heading("usage", "Usage");
        heading.left.push(Piece::new(Tone::Text, " 43%"));
        let frame = Stack {
            parts: vec![(Which::Usage, vec![heading])],
            ..Stack::default()
        }
        .place(40, 6, &mut Scroll::default());
        let theme = theme();
        let canvas = Canvas::new(&frame, 6, &theme);
        let runs = canvas.grid.runs();
        let ink = |word: &str| {
            runs.iter()
                .find(|run| run.text.contains(word))
                .unwrap()
                .look
                .ink
        };
        assert_eq!(ink("43%"), theme.look(Tone::Text).ink);
        assert_eq!(ink("USAGE"), theme.look(Tone::Dim).ink);
    }

    #[test]
    fn the_focus_mark_follows_the_highlight() {
        let canvas = |focused| Canvas::new(&frame("Fix", focused), 6, &theme());
        assert_eq!(canvas(true).grid.text(), "\n❯ Fix\n\n  9 working\n\n\n");
        assert_eq!(canvas(true).cursor, Some((5, 1)));
        assert_eq!(canvas(false).grid.text(), "\n  Fix\n\n▸ 9 working\n\n\n");
        assert_eq!(canvas(false).cursor, None);
        // While somebody types, the row that Enter takes has the highlight.
        let mut both = frame("Fix", true);
        both.rows[3].marked = true;
        let both = Canvas::new(&both, 6, &theme()).grid.text();
        assert_eq!(both, "\n❯ Fix\n\n▸ 9 working\n\n\n");
    }

    #[test]
    fn a_field_keeps_its_sign_on_its_first_row() {
        let focus = theme().paper().mark().ink;
        let signs = |at: Option<usize>| {
            let field = (0..3).map(|row| Line {
                cursor: (at == Some(row)).then_some(0),
                marked: at == Some(row),
                edge: (row == 0).then_some(FIELD),
                ..Line::new("prompt", vec![Piece::new(Tone::Text, "words")])
            });
            let stack = Stack {
                head: field.collect(),
                ..Stack::default()
            };
            let frame = stack.place(30, 6, &mut Scroll::default());
            let canvas = Canvas::new(&frame, 6, &theme());
            let runs = canvas.grid.runs().into_iter();
            let signs = runs.filter(|run| run.text.contains(FIELD));
            signs
                .map(|run| (run.y, run.look.ink == focus))
                .collect::<Vec<_>>()
        };
        assert_eq!(signs(Some(2)), [(1, true)]);
        assert_eq!(signs(None), [(1, false)]);
    }

    #[test]
    fn one_shade_lies_behind_every_row_of_the_highlighted_item() {
        let row = |key: &str, words: &str| Line::new(key, vec![Piece::new(Tone::Text, words)]);
        let title = Line {
            marked: true,
            ..row("a", "Rotate the keys")
        };
        let rows = vec![
            title,
            row("a", "Run it"),
            Line::blank(),
            row("a", "Allow once"),
            row("b", "Another"),
        ];
        let frame = Stack {
            parts: vec![(Which::Queue, rows)],
            ..Stack::default()
        }
        .place(30, 9, &mut Scroll::default());
        assert_eq!(frame.lit().iter().filter(|lit| **lit).count(), 4);
        let canvas = Canvas::new(&frame, 9, &theme());
        let shade = theme().ground(Ground::None, MARKED).fill().unwrap().paper;
        let runs = canvas.grid.runs();
        let shaded = runs.iter().filter(|run| run.look.paper == shade);
        let mut cells = [0; 9];
        for run in shaded {
            cells[usize::from(run.y)] += run.width;
        }
        let first = usize::from(frame.rows.iter().find(|row| row.marked).unwrap().y);
        let across = frame.rows[first].margins.across().len() as u16;
        assert_eq!(cells[first..first + 5], [across, across, across, across, 0]);
        let marks = canvas.grid.text().matches('▸').count();
        assert_eq!(marks, 1, "only its first row has the sign");
    }

    #[test]
    fn a_new_size_starts_over() {
        let mut painter = Painter::new(theme());
        painter.draw(&frame("Fix", true), 6, 0);
        assert!(painter.draw(&frame("Fix", true), 7, 0).contains("\x1b[2J"));
        assert!(!painter.draw(&frame("Fix", true), 7, 0).contains("\x1b[2J"));
        painter.forget();
        assert!(painter.draw(&frame("Fix", true), 7, 0).contains("\x1b[2J"));
    }

    /// A row with everything that can be a picture.
    fn drawn(gap: usize) -> Frame {
        let row = Line::new(
            "s",
            vec![
                Piece::Mark(Mark::Client(Client::Claude)),
                Piece::new(Tone::Working, " ● "),
                Piece::new(Tone::On, " Opus "),
                Piece::new(Tone::Dim, " Fable "),
            ],
        )
        .right(vec![Piece::Bar {
            left: 40,
            cells: 6,
            tone: Tone::Text,
        }]);
        let field = Line {
            cursor: Some(0),
            ..Line::new("prompt", vec![Piece::new(Tone::Text, "Fix")])
        };
        let mut head = vec![field];
        head.extend((0..gap).map(|i| Line::new(i.to_string(), vec![Piece::new(Tone::Dim, "x")])));
        Stack {
            head,
            parts: vec![(Which::Sessions, vec![row])],
            ..Stack::default()
        }
        .place(40, 12, &mut Scroll::default())
    }

    fn with_pictures() -> Theme {
        Theme {
            pictures: true,
            motion: true,
            ..theme()
        }
    }

    #[test]
    fn shapes_are_pictures_where_the_terminal_shows_them_and_text_elsewhere() {
        let row = |theme: Theme| {
            let canvas = Canvas::new(&drawn(0), 12, &theme);
            let shown: Vec<_> = canvas
                .pictures
                .iter()
                .map(|s| (s.x, s.y, s.picture.cells()))
                .collect();
            let text = canvas.grid.text().lines().nth(3).unwrap().to_owned();
            let on = canvas
                .grid
                .runs()
                .into_iter()
                .find(|r| r.look.paper.is_some() || r.look.swap);
            (text, shown, on.unwrap().text)
        };
        // Columns:           0         1         2         3
        //                    0123456789012345678901234567890123456789
        let (text, shown, on) = row(theme());
        assert_eq!(text, format!("     ●  Opus  Fable{:14}━━╾───", ""));
        assert_eq!((shown, on.as_str()), (vec![], " Opus "));

        let (text, shown, on) = row(with_pictures());
        assert_eq!(text, "     ●  Opus  Fable", "the words are the same");
        assert_eq!(
            on, "Opus",
            "the ends are round, so the color stops before them"
        );
        // The mark, both ends of the pill, and the bar.
        assert_eq!(shown, [(2, 3, 2), (7, 3, 1), (12, 3, 1), (33, 3, 6)]);

        let few = Theme {
            depth: Depth::Few,
            ..with_pictures()
        };
        assert!(row(few).1.is_empty());
    }

    fn moving() -> Theme {
        Theme {
            motion: true,
            ..theme()
        }
    }

    /// Two sessions around one that is done. They work, or they are done, too.
    fn at_work(works: bool) -> Frame {
        let row = |key: &str, works: bool| {
            let (tone, sign) = if works {
                (Tone::Working, "●")
            } else {
                (Tone::Done, "○")
            };
            let title = Piece::new(Tone::Title, " Fix it");
            Line::new(key, vec![Piece::new(tone, sign), title])
        };
        let field = Line {
            cursor: Some(3),
            ..Line::new("prompt", vec![Piece::new(Tone::Text, "Fix")])
        };
        let rows = vec![row("a", works), row("b", false), row("c", works)];
        Stack {
            head: vec![field],
            parts: vec![(Which::Sessions, rows)],
            ..Stack::default()
        }
        .place(30, 6, &mut Scroll::default())
    }

    // [screen.fast] [sessions.live]
    #[test]
    fn measured_output_quickens_the_sign_and_moves_nothing_else() {
        let turns = |output| {
            let spin = motion::Spinner::new(Client::Codex, None, output);
            let row = Line::new(
                "s",
                vec![
                    Piece::new(Tone::Spin(spin), "●"),
                    Piece::new(Tone::Title, " Task"),
                ],
            )
            .right(vec![Piece::new(Tone::Dim, "now")]);
            let frame = Stack {
                parts: vec![(Which::Sessions, vec![row])],
                ..Stack::default()
            }
            .place(48, 6, &mut Scroll::default());
            let mut canvas = Canvas::new(&frame, 6, &moving());
            let [sign] = canvas.works[..] else {
                panic!("{:?}", canvas.works)
            };
            let first = looks(&canvas.grid);
            let mut turns = 0;
            for step in 0..32 {
                canvas.advance(step, 0, |at| {
                    assert_eq!(at, sign.at);
                    turns += 1;
                });
                let mut fresh = Canvas::new(&frame, 6, &moving());
                fresh.turn(step);
                assert_eq!(canvas.grid, fresh.grid);
                assert_eq!(looks(&canvas.grid), first);
                let text = canvas.grid.text();
                assert!(text.contains(" Task") && text.contains("now"));
            }
            turns
        };
        let [waiting, slow, fast] = [0, 90, 230].map(turns);
        assert!(waiting < slow && slow < fast, "{waiting} {slow} {fast}");
    }

    // [screen.fast] [sessions.live]
    #[test]
    fn a_new_request_or_review_lights_once_then_holds_without_a_clock() {
        for (which, cue, tone, text) in [
            (Which::Queue, Cue::Request(0), Tone::Pulse, "3"),
            (Which::Sessions, Cue::Review(0), Tone::Good, "✓"),
            (Which::Sessions, Cue::Review(0), Tone::Good, "○"),
        ] {
            let row = Line {
                marked: which == Which::Sessions,
                ..Line::new("s", vec![Piece::new(tone, text)])
            };
            let frame = Stack {
                parts: vec![(which, vec![row])],
                ..Stack::default()
            }
            .place(48, 6, &mut Scroll::default());
            for (ink, paper) in [(236, 20), (20, 239), (20, 255)] {
                let theme = Theme {
                    colors: Some(Colors {
                        ink: Rgb([ink; 3]),
                        paper: Rgb([paper; 3]),
                    }),
                    ..moving()
                };
                let mut p = Painter::new(theme);
                p.draw(&frame, 6, 0);
                assert_eq!(p.wake_at(), None);
                let base = p.shown.clone().unwrap();
                assert!(!p.draw_with(&frame, 6, 0, Some(cue)).is_empty());
                let shown = p.shown.as_ref().unwrap();
                assert_eq!(shown.lights.len(), 1);
                let cells = looks(&shown.grid).into_iter().zip(looks(&base.grid));
                let lit: Vec<_> = cells.filter(|(now, before)| now != before).collect();
                assert_eq!(lit.len(), 1, "{lit:?}");
                assert!(!p.step(200).is_empty());
                assert!(!p.step(400).is_empty());
                assert_eq!(p.shown.as_ref().unwrap(), &base);
                assert_eq!(p.wake_at(), None);
                assert!(p.step(5_000).is_empty());
            }
        }
    }

    // [screen.fast] [sessions.live] [screen.widths]
    #[test]
    fn a_light_passes_behind_whole_letters_on_one_line_and_leaves_no_trace() {
        let title = "e\u{301}鍵👩‍🚀 مرحبا 1234567890界more";
        let row = Line {
            marked: true,
            ..Line::new(
                "s",
                vec![
                    Piece::new(Tone::Title, title),
                    Piece::new(Tone::Project(3), " Test"),
                ],
            )
            .right(vec![Piece::new(Tone::Dim, "1m")])
        };
        let frame = Stack {
            parts: vec![(Which::Sessions, vec![row])],
            ..Stack::default()
        }
        .place(70, 6, &mut Scroll::default());
        let cue = Cue::Output {
            start: 0,
            until: Cue::PASS,
        };
        for colors in [
            Colors {
                ink: Rgb([236; 3]),
                paper: Rgb([20; 3]),
            },
            Colors {
                ink: Rgb([20; 3]),
                paper: Rgb([239; 3]),
            },
        ] {
            let theme = Theme {
                colors: Some(colors),
                ..moving()
            };
            let base = Canvas::new(&frame, 6, &theme);
            let mut old = base.grid.clone();
            let mut p = Painter::new(theme);
            p.draw_with(&frame, 6, 0, Some(cue));
            let [light] = &p.shown.as_ref().unwrap().lights[..] else {
                panic!()
            };
            assert!(light.width <= 24 && light.letters.len() < usize::from(light.width));
            for step in 0..=14 {
                let ms = step * motion::STEP;
                let bytes = p.step(ms);
                let shown = p.shown.as_ref().unwrap();
                assert_eq!(shown.grid.text(), base.grid.text());
                assert_eq!(shown.pictures, base.pictures);
                assert!(!bytes.contains("Test") && !bytes.contains("more"));
                assert!(!bytes.contains("👩") && !bytes.contains("e\u{301}"));
                if step == 0 {
                    old = shown.grid.clone();
                } else if !bytes.is_empty() {
                    let body = bytes
                        .strip_prefix("\x1b[?2026h")
                        .unwrap()
                        .strip_suffix(END_FRAME)
                        .unwrap();
                    crate::grid::tests::play(&mut old, body);
                }
                assert_eq!(old, shown.grid, "step {step}");
                if step == 6 {
                    assert_ne!(old, base.grid);
                }
            }
            assert_eq!(old, base.grid);
            assert_eq!(p.wake_at(), None);
        }
        for theme in [
            Theme {
                colors: None,
                ..moving()
            },
            Theme {
                depth: Depth::None,
                ..moving()
            },
            Theme {
                depth: Depth::Few,
                ..moving()
            },
            Theme {
                colors: Some(Colors {
                    ink: Rgb([130; 3]),
                    paper: Rgb([100; 3]),
                }),
                ..moving()
            },
        ] {
            let canvas = Canvas::with_cue(&frame, 6, &theme, Some(cue));
            assert!(canvas.lights.is_empty());
        }
    }

    // [screen.rows] Words never shimmer. Only the paper behind them does, in gray.
    #[test]
    fn a_light_is_gray_and_changes_nothing_about_the_words() {
        const ROWS: u16 = 48;
        let spin = motion::Spinner::new(Client::Claude, None, 400);
        let tones = [
            Tone::Flow,
            Tone::Pulse,
            Tone::Spin(spin),
            Tone::Working,
            Tone::Good,
            Tone::Title,
            Tone::Text,
        ];
        let texts = [
            "Landing · demo/site#8 2/3 checks passed",
            "Task",
            "●",
            "✓",
            "↗",
        ];
        let part = |which, marked: usize| {
            let pairs = tones
                .iter()
                .flat_map(|tone| texts.map(|text| (*tone, text)));
            let rows = pairs.enumerate().map(|(i, (tone, text))| Line {
                marked: i == marked,
                ..Line::new(i.to_string(), vec![Piece::new(tone, text)])
                    .right(vec![Piece::new(tone, "Landing")])
            });
            let stack = Stack {
                parts: vec![(which, rows.collect())],
                ..Stack::default()
            };
            stack.place(90, ROWS, &mut Scroll::default())
        };
        let colors = |ink, paper| {
            Some(Colors {
                ink: Rgb([ink; 3]),
                paper: Rgb([paper; 3]),
            })
        };
        // The ink of the last one is hard to read, so only words in Vapor's own colors get a light.
        let inks = [(237, 10), (230, 20), (28, 255), (20, 239), (130, 100)];
        let themes = inks.map(|(ink, paper)| Theme {
            colors: colors(ink, paper),
            ..moving()
        });
        // Nobody knows which grays fit unknown colors, and few colors have none.
        let without = [
            Theme {
                colors: None,
                ..moving()
            },
            Theme {
                depth: Depth::Few,
                ..moving()
            },
        ];
        let output = Cue::Output {
            start: 0,
            until: Cue::PASS,
        };
        let marked = |tone: usize, text: usize| tone * texts.len() + text;
        for (which, row, cue) in [
            (Which::Sessions, marked(0, 0), None),
            (Which::Sessions, marked(5, 0), Some(output)),
            (Which::Sessions, marked(4, 3), Some(Cue::Review(0))),
            (Which::Queue, marked(1, 0), Some(Cue::Request(0))),
        ] {
            let frame = part(which, row);
            for (theme, lights) in themes
                .iter()
                .map(|theme| (theme, true))
                .chain(without.iter().map(|theme| (theme, false)))
            {
                let base = Canvas::new(&frame, ROWS, theme).grid;
                let (words, before) = (still(&base), looks(&base));
                let mut canvas = Canvas::with_cue(&frame, ROWS, theme, cue);
                let mut lit = 0;
                for step in 0..200 {
                    canvas.advance(step, step as u64 * motion::STEP, |_| {});
                    assert_eq!(still(&canvas.grid), words);
                    let cells = looks(&canvas.grid).into_iter().zip(&before);
                    for (i, (now, before)) in cells.enumerate() {
                        let paper = before.paper;
                        assert_eq!(Look { paper, ..now }, *before, "step {step}, {cue:?}");
                        if now.paper == paper {
                            continue;
                        }
                        // The highlight stands out already. Only a cue can light its row.
                        let y = (i / usize::from(frame.cols)) as u16;
                        let row = frame.rows.iter().find(|row| row.y == y).unwrap();
                        let tone = tones[row.key.parse::<usize>().unwrap() / texts.len()];
                        let may = if row.marked {
                            cue.is_some()
                        } else {
                            tone == Tone::Flow
                        };
                        assert!(may, "step {step}, {cue:?}, {tone:?}");
                        lit += 1;
                        let Some(Paint::Rgb(gray @ Rgb([r, g, b]))) = now.paper else {
                            panic!("{now:?}")
                        };
                        assert!(r == g && g == b, "{gray:?}");
                        let ink = match now.ink {
                            Some(Paint::Rgb(ink)) => ink,
                            _ => theme.colors.unwrap().ink,
                        };
                        assert!(gray.contrast(ink) >= 4.6, "{ink:?} on {gray:?}");
                    }
                }
                assert_eq!(lit > 0, lights, "{theme:?}, {cue:?}");
            }
        }
    }

    // [screen.rows] [screen.select]
    #[test]
    fn a_light_goes_around_selected_letters() {
        let words = "Landing · demo/site#8 2/3 checks passed";
        let row = Line {
            selected: Some(8..20),
            ..Line::new("s", vec![Piece::new(Tone::Flow, words)])
        };
        let stack = Stack {
            parts: vec![(Which::Sessions, vec![row])],
            ..Stack::default()
        };
        let frame = stack.place(70, 6, &mut Scroll::default());
        let mut selected = frame.rows.iter().filter_map(|row| row.selected.clone());
        let selected = selected.next().unwrap();
        let mut canvas = Canvas::new(&frame, 6, &moving());
        let before = looks(&canvas.grid);
        let mut lit = 0;
        for step in 0..64 {
            canvas.turn(step);
            let cells = looks(&canvas.grid).into_iter().zip(&before);
            for (i, _) in cells.enumerate().filter(|(_, (now, was))| now != *was) {
                assert!(!selected.contains(&(i as u16 % frame.cols)), "step {step}");
                lit += 1;
            }
        }
        assert!(lit > 0, "the other words have their light");
    }

    /// The look of each cell.
    fn looks(grid: &Grid) -> Vec<Look> {
        let runs = grid.runs().into_iter();
        runs.flat_map(|run| std::iter::repeat_n(run.look, run.width.into()))
            .collect()
    }

    /// The words, with the same sign for whatever turns.
    fn still(grid: &Grid) -> String {
        let turns = |c: char| ('\u{2800}'..='\u{28ff}').contains(&c) || c == '●';
        grid.text().replace(turns, "●")
    }

    // [screen.fast]
    #[test]
    fn a_step_writes_the_signs_of_what_works_and_nothing_else() {
        let mut painter = Painter::new(moving());
        let mut terminal = vapor_vt::VtScreen::new(6, 30, 0);
        let mut show = |bytes: &str| {
            terminal.feed(bytes.as_bytes());
            let rows = terminal.visible_lines();
            rows.iter().map(|row| row.trim().to_owned()).collect()
        };
        let first: Vec<String> = show(&painter.draw(&at_work(true), 6, 0));
        assert_eq!(first[3..], ["⢎ Fix it", "○ Fix it", "⡱ Fix it"]);
        assert_eq!(painter.wake_at(), Some(motion::STEP));
        assert_eq!(painter.step(motion::STEP - 1), "", "it isn't due");
        let bytes = painter.step(motion::STEP);
        let next = show(&bytes);
        assert_eq!(next[3..], ["⢣ Fix it", "○ Fix it", "⡜ Fix it"]);
        assert_eq!(next[..3], first[..3]);
        // The cursor goes back to the prompt.
        assert!(bytes.ends_with("\x1b[2;6H\x1b[?2026l"), "{bytes:?}");
        assert!(bytes.len() < 90, "{} bytes", bytes.len());
        // A frame between two steps leaves the signs where they are.
        assert_eq!(painter.draw(&at_work(true), 6, motion::STEP + 1), "");
        assert_eq!(painter.wake_at(), Some(2 * motion::STEP));
    }

    // [screen.fast]
    #[test]
    fn nothing_steps_while_nothing_works_or_nothing_may_move() {
        let later = |theme, works| {
            let mut painter = Painter::new(theme);
            let shown = painter.draw(&at_work(works), 6, 0);
            (painter.wake_at(), painter.step(60_000), shown.contains('●'))
        };
        assert_eq!(later(moving(), false), (None, String::new(), false));
        // The dot stands still for people who don't want motion, and without colors.
        let plain = Theme {
            depth: Depth::None,
            ..moving()
        };
        for theme in [theme(), plain] {
            assert_eq!(later(theme, true), (None, String::new(), true));
        }
        let mut painter = Painter::new(moving());
        painter.elsewhere = true;
        painter.draw(&at_work(true), 6, 0);
        assert_eq!(painter.wake_at(), Some(motion::SLOW));
        // No light passes at the edge of someone's view. What it lit is restored at once.
        let landing = Stack {
            parts: vec![(
                Which::Sessions,
                vec![Line::new(
                    "s",
                    vec![Piece::new(Tone::Flow, "Landing · checks passed")],
                )],
            )],
            ..Stack::default()
        }
        .place(40, 6, &mut Scroll::default());
        painter.elsewhere = false;
        painter.draw(&landing, 6, 0);
        while painter.shown.as_ref().unwrap().grid == Canvas::new(&landing, 6, &moving()).grid {
            let at = painter.wake_at().unwrap();
            painter.step(at);
        }
        painter.elsewhere = true;
        assert_ne!(painter.draw(&landing, 6, 0), "");
        let shown = painter.shown.as_ref().unwrap();
        assert_eq!(shown.grid, Canvas::new(&landing, 6, &moving()).grid);
        assert_eq!(painter.wake_at(), None);
    }

    #[test]
    fn vapors_own_mark_stands_where_its_sign_would() {
        use crate::fit::Token;
        use crate::view::Head;

        assert_eq!(Mark::SIGN, "♨︎");
        assert_eq!(
            Safe::new(Mark::SIGN).width(),
            usize::from(Mark::Vapor.cells())
        );
        for (tall, y, sign) in [(false, 0, 3), (true, 1, 1)] {
            let canvas = |theme: Theme| {
                let head = Head::of(Which::Prompt).left(vec![Token::new(Tone::Title, "Claude")]);
                let stack = Stack {
                    head: head.rows(56, tall, true),
                    tall,
                    ..Stack::default()
                };
                let frame = stack.place(60, 6, &mut Scroll::default());
                Canvas::new(&frame, 6, &theme)
            };
            let row = |canvas: &Canvas| canvas.grid.text().lines().nth(y).unwrap().to_owned();
            let words = canvas(theme());
            assert!(words.pictures.is_empty());
            let at = crate::view::letters(&row(&words)).position(|(c, _)| c == Mark::SIGN);
            assert_eq!(at, Some(sign), "{}", row(&words));

            // The picture is a little wider than the sign. All words stay where they are.
            let drawn = canvas(with_pictures());
            assert_eq!(row(&drawn), row(&words).replace(Mark::SIGN, " "));
            let [mark] = &drawn.pictures[..] else {
                panic!("{:?}", drawn.pictures);
            };
            let middle = usize::from(mark.x + mark.picture.cells() / 2);
            assert_eq!((middle, usize::from(mark.y)), (sign, y));
        }
    }

    #[test]
    fn a_row_that_moves_takes_its_pictures_along() {
        let (mut painter, mut wall) = (Painter::new(with_pictures()), Wall::default());
        let mut show = |gap, ms| {
            let bytes = painter.draw(&drawn(gap), 12, ms);
            wall.play(&bytes);
            let pictures = Canvas::new(&drawn(gap), 12, &with_pictures()).pictures;
            let mut wanted: Vec<_> = pictures
                .iter()
                .map(|s| (s.x, s.y, s.picture.cells()))
                .collect();
            wanted.sort_unstable();
            assert_eq!(wall.places(), wanted);
            (bytes, wall.sent)
        };
        assert_eq!(show(0, 0).1, 4);
        assert_eq!(show(0, 0).0, "");
        let (bytes, sent) = show(2, 0);
        assert_eq!(sent, 4, "nothing is sent again");
        assert!(bytes.len() < 1_000, "{} bytes", bytes.len());
        // Another font size needs other pictures.
        painter.resize(Size {
            cols: 40,
            rows: 12,
            width: 400,
            height: 240,
        });
        let bytes = painter.draw(&drawn(2), 12, 0);
        wall.play(&bytes);
        assert_eq!((wall.sent, wall.places().len()), (8, 4));
        wall.play(&painter.close());
        assert!(wall.places().is_empty());
    }

    #[test]
    fn a_ripple_starts_at_the_text_cursor_and_goes_once_it_has_faded() {
        let mut painter = Painter::new(with_pictures());
        let mut wall = Wall::default();
        // Nothing works, so no sign moves meanwhile.
        let drawn = |gap| {
            let mut frame = drawn(gap);
            for spot in frame.rows.iter_mut().flat_map(|row| &mut row.spots) {
                if let What::Words(_, tone @ Tone::Working) = &mut spot.what {
                    *tone = Tone::Done;
                }
            }
            frame
        };
        assert_eq!(painter.ripple(0), "", "there is no frame yet");
        wall.play(&painter.draw(&drawn(0), 12, 0));
        let bytes = painter.ripple(1_000);
        assert!(bytes.contains("v=2") && bytes.ends_with("\x1b[2;3H\x1b[?2026l"));
        wall.play(&bytes);
        assert_eq!(wall.places().len(), 5);
        // The list may change while it plays.
        wall.play(&painter.draw(&drawn(1), 12, 1_200));
        assert_eq!(wall.places().len(), 5);
        assert_eq!(
            painter.draw(&drawn(1), 12, 9_000),
            "",
            "it isn't worth a wake"
        );
        wall.play(&painter.draw(&drawn(2), 12, 9_000));
        assert_eq!(wall.places().len(), 4);

        let mut still = Painter::new(Theme {
            motion: false,
            ..with_pictures()
        });
        still.draw(&drawn(0), 12, 0);
        assert_eq!(still.ripple(0), "");
        assert_eq!(still.flash((4, 0), 6, 0), "");

        // A light takes the place of a ring that still plays.
        wall.play(&painter.ripple(10_000));
        let bytes = painter.flash((4, 0), 6, 10_100);
        assert!(bytes.contains("\x1b[1;5H") && bytes.ends_with("\x1b[2;3H\x1b[?2026l"));
        wall.play(&bytes);
        assert_eq!(wall.places().len(), 5);
    }

    #[test]
    fn switches_and_keycaps_draw_kitty_pictures_and_fall_back_to_plain_text() {
        use crate::layout::{Margins, Stack};
        use crate::view::{Line, Piece, Which};

        let row = Line::new(
            "cue",
            vec![
                Piece::keycap("⌘,"),
                Piece::new(Tone::Dim, "  Remote Control  "),
                Piece::switch(true, Tone::Good),
                Piece::new(Tone::Dim, " "),
                Piece::switch(false, Tone::Dim),
            ],
        );
        let mut stack = Stack::default();
        stack.parts.push((Which::Setup, vec![row]));
        let frame = stack.place(50, 5, &mut crate::layout::Scroll::default());

        // Plain terminal fallback renders exact-width Unicode text with zero Kitty pictures.
        let plain = Canvas::new(&frame, 5, &Theme::default());
        assert!(plain.pictures.is_empty());
        let plain_text = plain.grid.text();
        assert!(plain_text.contains("[⌘,]"), "{plain_text}");
        assert!(plain_text.contains("[─●]"), "{plain_text}");
        assert!(plain_text.contains("[○─]"), "{plain_text}");

        // Kitty graphics mode emits Keycap + two Switch pictures while keeping keycap text sharp.
        let rich = Canvas::new(&frame, 5, &with_pictures());
        assert_eq!(rich.pictures.len(), 3, "{:?}", rich.pictures);
        assert!(matches!(
            rich.pictures[0].picture,
            Picture::Keycap { cells: 4, .. }
        ));
        assert!(matches!(
            rich.pictures[1].picture,
            Picture::Switch { on: true, .. }
        ));
        assert!(matches!(
            rich.pictures[2].picture,
            Picture::Switch { on: false, .. }
        ));
        assert!(rich.grid.text().contains(" ⌘, "), "{}", rich.grid.text());
        assert!(
            !rich.grid.text().contains("[─●]"),
            "switch picture replaces Unicode fallback"
        );
        // Same total column alignment in both modes.
        let margins = Margins::of(50);
        assert_eq!(rich.pictures[0].x, margins.left);
    }
}
