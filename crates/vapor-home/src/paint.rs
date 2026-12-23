// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Draws a frame: the cells, the pictures, and the text cursor.

use crate::bar;
use crate::grid::{Grid, Safe};
use crate::layout::{Frame, Region, Row, Spot, What, is_pill};
use crate::motion::{self, Times};
use crate::pictures::{self, Album, Picture, Shown};
use crate::theme::{ACCENT, Look, Paint, Paper, Rgb, Theme};
use crate::view::{Card, CellWidth, Form, Ground, Tone};
use std::fmt::Write;
use std::ops::Range;
use vapor_os::terminal::Size;

/// The signs at both ends of a card's row.
const fn signs(card: Card) -> Option<[char; 2]> {
    match card {
        Card::None => None,
        Card::Top => Some(['╭', '╮']),
        Card::Side => Some(['│', '│']),
        Card::Rule => Some(['├', '┤']),
        Card::End => Some(['╰', '╯']),
    }
}

/// Everything on screen, before it becomes bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canvas {
    pub grid: Grid,
    pub pictures: Vec<Shown>,
    pub cursor: Option<(u16, u16)>,
    /// The terminal has to say where the pointer is, because a preview follows it.
    pub follows: bool,
}

impl Canvas {
    pub fn new(frame: &Frame, rows: u16, theme: &Theme) -> Self {
        let mut canvas = Self {
            grid: Grid::new(frame.cols, rows),
            pictures: Vec::new(),
            cursor: None,
            follows: frame.previews,
        };
        let papers = Papers::new(theme);
        let line = papers.own.line();
        for (x, rows) in &frame.thumbs {
            for y in rows.clone() {
                let sign = Safe::new("▕");
                canvas.grid.put_in(*x..x.saturating_add(1), y, &sign, line);
            }
        }
        let main = frame.main();
        // The mark stands beside every row of a tile, because a tile is one thing.
        let tile = main.map(|i| &frame.rows[i]);
        let tile = tile.filter(|row| row.region == Region::Tiles && row.cursor.is_none());
        for (i, row) in frame.rows.iter().enumerate() {
            let y = row.y;
            let (own, ground) = papers.of(row);
            canvas.card(row, line);
            if row.form == Form::Rule {
                canvas.rule(row, if row.lit { papers.own.mark() } else { line });
            }
            let title = row.form == Form::Title;
            if let Some(look) = own.fill() {
                let cells = if title {
                    row.margins.across()
                } else {
                    row.around()
                };
                canvas.grid.fill(cells, y, look);
            }
            if let Some(look) = ground.and_then(Paper::fill) {
                canvas.grid.fill(row.on_ground(), y, look);
            }
            let (start, end) = row.sides();
            let mark = if row.form != Form::Row {
                None
            } else if main == Some(i) || tile.is_some_and(|tile| tile.item() == row.item()) {
                canvas.cursor = row.cursor.map(|x| (x, y)).or(canvas.cursor);
                // A corner in the color of the mark keeps the card closed.
                let corner = signs(row.card).filter(|_| row.card.is_line());
                let sign = corner.map_or('▎', |[first, _]| first);
                Some((start, sign, papers.own.mark()))
            } else if row.marked {
                let inside = u16::from(row.card != Card::None);
                Some((start + inside, '▸', papers.own.look(Tone::Text)))
            } else {
                row.edge.map(|c| (start, c, line))
            };
            let mut put = |x: u16, sign: char, look| {
                let sign = Safe::new(&sign.to_string());
                canvas.grid.put_in(x..x + 1, y, &sign, look);
            };
            if let Some((x, sign, look)) = mark {
                put(x, sign, look);
            }
            // On a small pane the end of a card has the cell that shows how far a list goes.
            let scrolls = |(x, rows): &(u16, Range<u16>)| *x == end && rows.contains(&y);
            if row.card == Card::Side && frame.thumbs.iter().any(scrolls) {
                put(end, '┃', papers.own.look(Tone::Dim));
            }
            for spot in &row.spots {
                canvas.put(spot, row, ground.unwrap_or(own), theme.motion);
            }
        }
        canvas
    }

    /// The hairlines of a card. One that runs across leaves a space around its words.
    fn card(&mut self, row: &Row, look: Look) {
        let Some(signs) = signs(row.card) else {
            return;
        };
        let (start, end) = row.sides();
        if row.card.is_line() {
            let across = Safe::new(&"─".repeat(usize::from(end - start - 1)));
            self.grid.put_in(start + 1..end, row.y, &across, look);
            for spot in row.spots.iter().filter(|spot| spot.width > 0) {
                let around = spot.x - 1..(spot.x + spot.width + 1).min(end);
                let space = Safe::new(&" ".repeat(around.len()));
                self.grid.put_in(around, row.y, &space, Look::default());
            }
        }
        for (x, sign) in [start, end].into_iter().zip(signs) {
            let sign = Safe::new(&sign.to_string());
            self.grid.put_in(x..x + 1, row.y, &sign, look);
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

    fn put(&mut self, spot: &Spot, row: &Row, paper: &Paper, motion: bool) {
        let y = row.y;
        let art = paper.art();
        let end = spot.x.saturating_add(spot.width).min(row.margins.end());
        let mut put = |offset: u16, text: &Safe, look| {
            self.grid
                .put_in(spot.x.saturating_add(offset)..end, y, text, look);
        };
        // A glow extends one cell on either side of its dot, within the column.
        let mut show = |x: u16, picture: Picture| {
            if x >= row.margins.from && picture.cells() <= row.margins.end().saturating_sub(x) {
                self.pictures.push(Shown { x, y, picture });
            }
        };
        match (&spot.what, art) {
            (What::Words(text, tone), art) => {
                let mut look = paper.look(*tone);
                if matches!(row.form, Form::Rule | Form::Title) {
                    // Only the heading above the highlight stands out.
                    match tone {
                        Tone::Name | Tone::Title if row.lit => look.bold = true,
                        Tone::Name | Tone::Title | Tone::Text if !row.lit => {
                            look = paper.look(Tone::Dim);
                        }
                        _ => {}
                    }
                }
                if *tone == Tone::Name {
                    put(0, &Safe::new(&text.as_str().to_uppercase()), look);
                } else {
                    put(0, text, look);
                }
                if art.is_none() {
                    return;
                }
                if *tone == Tone::On
                    && let Some(Paint::Rgb(color)) = look.paper
                    && is_pill(text)
                    && spot.width > 2
                {
                    // Round ends take the place of the space on both sides.
                    for (offset, right) in [(0, false), (spot.width - 1, true)] {
                        put(offset, &Safe::new(" "), paper.plain());
                        show(spot.x + offset, Picture::Cap { right, color });
                    }
                }
                let word = text.as_str().trim_start();
                if *tone == Tone::Working
                    && let Some(Paint::Rgb(color)) = look.ink
                    && word.trim_end() == "●"
                    && motion
                {
                    let before = &text.as_str()[..text.as_str().len() - word.len()];
                    let dot = spot.x + before.width() as u16;
                    if let Some(x) = dot.checked_sub(1) {
                        show(x, Picture::Glow { color });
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
                    let (slice, ink) = (slice.clone(), colors.ink);
                    show(spot.x, Picture::Curve { slice, ink });
                } else {
                    for (x, text, look) in slice.cells(paper) {
                        put(x, &text, look);
                    }
                }
                if let Some((x, words)) = slice.label() {
                    let look = paper.look(Tone::Text);
                    put(x, &Safe::new(&words), look);
                }
            }
            (What::Mark(client), Some(colors)) => {
                let color = colors.ink;
                show(
                    spot.x,
                    Picture::Mark {
                        client: *client,
                        color,
                    },
                );
            }
            (What::Mark(_), None) => {}
        }
    }
}

/// What rows stand on.
struct Papers {
    own: Paper,
    heading: Paper,
    shown: Paper,
    soft: Option<Paper>,
    alarm: Option<Paper>,
    alarm_shown: Paper,
}

impl Papers {
    fn new(theme: &Theme) -> Self {
        Self {
            own: theme.paper(),
            heading: theme.heading(),
            shown: theme.shown(),
            soft: theme.ground(Ground::Soft),
            alarm: theme.ground(Ground::Alarm),
            alarm_shown: theme.alarm_shown(),
        }
    }

    /// What lies behind a row, and the ground on top of that.
    fn of(&self, row: &Row) -> (&Paper, Option<&Paper>) {
        let own = match row.form {
            Form::Title if row.lit => &self.heading,
            Form::Row if row.shown => &self.shown,
            _ => &self.own,
        };
        let ground = match row.ground {
            Ground::None => None,
            // The highlight covers a low tile. Keep the red that says it needs you.
            Ground::Alarm if row.shown && row.wide => Some(&self.alarm_shown),
            _ if row.shown && row.wide => None,
            Ground::Soft => self.soft.as_ref(),
            Ground::Alarm => self.alarm.as_ref(),
        };
        (own, ground)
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
    /// The picture of the last ripple, and when it has faded.
    ripple: Option<(u32, u64)>,
}

impl Painter {
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            shown: None,
            size: (0, 0),
            cell: pictures::CELL,
            album: Album::default(),
            ripple: None,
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
        out.push_str(CLICKS);
        if let Some(Paint::Rgb(Rgb([r, g, b]))) = self.theme.paper().mark().ink {
            let _ = write!(out, "\x1b]12;#{r:02x}{g:02x}{b:02x}\x07");
        }
        self.clear_pictures(out);
        Canvas {
            grid: Grid::new(cols, rows),
            pictures: Vec::new(),
            cursor: None,
            follows: false,
        }
    }

    fn clear_pictures(&mut self, out: &mut String) {
        self.album.clear(out);
        if let Some((id, _)) = self.ripple.take() {
            pictures::drop_image(out, id);
        }
    }

    /// The last bytes before the screen goes. They remove the pictures.
    pub fn close(&mut self) -> String {
        let mut out = String::new();
        self.clear_pictures(&mut out);
        out
    }

    /// A ring that leaves the text cursor, for a session that has just started. The terminal
    /// plays it over the frame that was drawn last.
    pub fn ripple(&mut self, ms: u64) -> String {
        let mut out = String::new();
        let canvas = self.shown.as_ref().filter(|_| self.theme.motion);
        let art = self.theme.paper().art();
        let (Some((x, y)), Some(_)) = (canvas.and_then(|c| c.cursor), art) else {
            return out;
        };
        if let Some((id, _)) = self.ripple.take() {
            pictures::drop_image(&mut out, id);
        }
        // A cell is about twice as high as it is wide.
        let reach = (motion::REACH, motion::REACH / 2);
        let from = (x.saturating_sub(reach.0), y.saturating_sub(reach.1));
        let area = (
            (x + reach.0).min(self.size.0) - from.0,
            (y + reach.1).min(self.size.1) - from.1,
        );
        let film = motion::ripple(ACCENT, area, (x - from.0, y - from.1));
        let (id, copy) = (self.album.number(), self.album.number());
        motion::play(&mut out, id, Times::Once, &film);
        pictures::place(&mut out, (id, copy), from, area);
        self.ripple = Some((id, ms + u64::from(motion::RIPPLE)));
        together(&format!("{out}\x1b[{};{}H", y + 1, x + 1))
    }

    /// The bytes that turn what the terminal shows into this frame. There are none when
    /// nothing changed.
    pub fn draw(&mut self, frame: &Frame, rows: u16, ms: u64) -> String {
        let size = (frame.cols, rows);
        let new = Canvas::new(frame, rows, &self.theme);
        let mut out = String::new();
        let old = match self.shown.take() {
            Some(old) if self.size == size => old,
            _ => self.wipe(size, &mut out),
        };
        new.grid.changes(&old.grid, &mut out);
        if new.pictures != old.pictures {
            self.album.changes(&new.pictures, self.cell, &mut out);
        }
        if new.follows != old.follows {
            out.push_str(if new.follows { MOVES } else { CLICKS });
        }
        // A ripple that has faded can't be seen, so it goes when something else changes.
        if let Some((id, end)) = self.ripple
            && ms >= end
            && !out.is_empty()
        {
            pictures::drop_image(&mut out, id);
            self.ripple = None;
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

/// The terminal says when the pointer comes to another cell.
const MOVES: &str = "\x1b[?1003h";
/// It reports only clicks and the wheel. Some terminals know one of the two modes at a time,
/// so clicks have to be asked for again.
const CLICKS: &str = "\x1b[?1003l\x1b[?1000h";

/// The guard also has to finish a frame when a signal interrupts its write.
pub(crate) const END_FRAME: &str = "\x1b[?2026l";

/// The terminal shows everything between these two at once.
fn together(bytes: &str) -> String {
    format!("\x1b[?2026h{bytes}{END_FRAME}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Scroll, Stack};
    use crate::pictures::tests::Wall;
    use crate::theme::{Colors, Depth};
    use crate::view::{Card, Line, Piece, Which};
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

    #[test]
    fn a_low_tile_that_needs_you_gets_redder_under_the_highlight() {
        use crate::theme::Paint;

        let red = |ground, shown| {
            let mut frame = frame("Fix", false);
            let tile = frame.rows.iter_mut().find(|r| r.key == "s").unwrap();
            tile.region = Region::Tiles;
            tile.wide = true;
            tile.ground = ground;
            tile.shown = shown;
            let cells = tile.around();
            let canvas = Canvas::new(&frame, 6, &theme());
            let title = canvas
                .grid
                .runs()
                .into_iter()
                .find(|run| run.text.contains("9 working"))
                .unwrap();
            assert_eq!(title.x..title.x + title.width, cells);
            let Some(Paint::Rgb(Rgb([r, g, _]))) = title.look.paper else {
                panic!("the tile has no background");
            };
            r.saturating_sub(g)
        };
        let alarm = red(Ground::Alarm, false);
        assert!(alarm > 0);
        assert!(red(Ground::Alarm, true) > alarm);
        assert_eq!(red(Ground::Soft, true), 0);
    }

    #[test]
    fn the_orange_mark_follows_the_highlight() {
        let canvas = |focused| Canvas::new(&frame("Fix", focused), 6, &theme());
        assert_eq!(canvas(true).grid.text(), "\n▎ Fix\n\n  9 working\n\n\n");
        assert_eq!(canvas(true).cursor, Some((5, 1)));
        assert_eq!(canvas(false).grid.text(), "\n  Fix\n\n▎ 9 working\n\n\n");
        assert_eq!(canvas(false).cursor, None);
        // A field with the text cursor has the orange mark, and the row it aims at has `▸`.
        let mut both = frame("Fix", true);
        both.rows[3].marked = true;
        let both = Canvas::new(&both, 6, &theme()).grid.text();
        assert_eq!(both, "\n▎ Fix\n\n▸ 9 working\n\n\n");
    }

    /// A row outside of a card, and a card with every kind of row.
    fn card(cols: u16, on: Option<Card>) -> Frame {
        let row = |card, left: &str, right: &str| {
            let right = vec![Piece::new(Tone::Dim, right)];
            Line::new(left, vec![Piece::new(Tone::Text, left)])
                .right(right)
                .card(card)
        };
        let mut lines = vec![
            row(Card::None, "Above", "right"),
            row(Card::Top, "Opus", "32%"),
            row(Card::Side, "Fix it", "end"),
            row(Card::Rule, "Models", "Esc"),
            row(Card::Side, "Sonnet", "9%"),
            row(Card::End, "api", "Enter"),
        ];
        for line in &mut lines {
            line.marked = Some(line.card) == on;
        }
        Stack {
            head: lines,
            ..Stack::default()
        }
        .place(cols, 7, &mut Scroll::default())
    }

    #[test]
    fn a_card_joins_its_rows_and_keeps_their_words_under_each_other() {
        let text = |cols, on| {
            let canvas = Canvas::new(&card(cols, on), 7, &theme());
            canvas.grid.text()
        };
        let expected = "
  Above                          right
╭─ Opus ──────────────────────── 32% ─╮
│ Fix it                          end │
├─ Models ────────────────────── Esc ─┤
│ Sonnet                           9% │
╰─ api ─────────────────────── Enter ─╯
";
        assert_eq!(text(39, None), expected);
        // One more column of the pane beside the frame, where a long list shows its place.
        let expected = "
   Above                                       right
 ╭─ Opus ───────────────────────────────────── 32% ─╮
 │ Fix it                                       end │
 ├─ Models ─────────────────────────────────── Esc ─┤
 │ Sonnet                                        9% │
 ╰─ api ──────────────────────────────────── Enter ─╯
";
        assert_eq!(text(54, None), expected);
        for cols in 34..=130 {
            for row in text(cols, None).lines().skip(2) {
                let cells: Vec<char> = row.chars().collect();
                let (start, end) = (usize::from(cols > 51), cells.len() - 1);
                let sides = |cell: usize| "╭│├╰╮┤╯".contains(cells[cell]);
                assert!(sides(start) && sides(end), "{cols}: {row}");
                let lines = cells.iter().filter(|c| "╭│├╰╮┤╯".contains(**c)).count();
                assert_eq!(lines, 2, "{cols}: {row}");
            }
        }
        // The words need every cell of a narrower pane.
        let expected = "
  Above                    right
  Opus                       32%
  Fix it                     end
  Models                     Esc
  Sonnet                      9%
  api                      Enter
";
        assert_eq!(text(33, None), expected);
    }

    #[test]
    fn the_mark_leaves_a_card_closed() {
        let signs = |on, cursor: Option<usize>| {
            let mut frame = card(39, Some(on));
            if let Some(row) = cursor {
                frame.rows[row].cursor = Some(5);
            }
            let canvas = Canvas::new(&frame, 7, &theme());
            let runs = canvas.grid.runs();
            let marks = runs.iter().filter(|run| run.look == theme().paper().mark());
            let marks: Vec<_> = marks.map(|run| run.text.clone()).collect();
            let rows = canvas.grid.text();
            let starts = rows
                .lines()
                .skip(2)
                .map(|row| row.chars().take(2).collect::<String>());
            (starts.collect::<Vec<_>>(), marks)
        };
        let (rows, marks) = signs(Card::Side, None);
        assert_eq!(rows, ["╭─", "▎ ", "├─", "│▸", "╰─"]);
        assert_eq!(marks, ["▎"]);
        // A corner takes the color of the mark.
        let (rows, marks) = signs(Card::End, None);
        assert_eq!(rows, ["╭─", "│ ", "├─", "│ ", "╰─"]);
        assert_eq!(marks, ["╰"]);
        // The field has the text cursor, and the list its highlight.
        let (rows, _) = signs(Card::Rule, Some(3));
        assert_eq!(rows, ["╭─", "▎ ", "├▸", "│ ", "╰─"]);
    }

    #[test]
    fn the_end_of_a_card_shows_how_far_its_list_goes_on_a_small_pane() {
        let mut frame = card(39, None);
        frame.thumbs.push((38, 3..5));
        let text = Canvas::new(&frame, 7, &theme()).grid.text();
        let ends: String = text.lines().filter_map(|row| row.chars().nth(38)).collect();
        assert_eq!(ends, "╮┃┤│╯");
        // A wider pane has a cell for it beside the card.
        let mut frame = card(54, None);
        frame.thumbs.push((53, 3..5));
        let text = Canvas::new(&frame, 7, &theme()).grid.text();
        let ends: Vec<_> = text.lines().filter(|row| row.ends_with('▕')).collect();
        assert_eq!(ends.len(), 2);
        assert!(ends[0].ends_with("│▕") && ends[1].ends_with("┤▕"));
    }

    // [screen.tap]
    #[test]
    fn the_terminal_says_where_the_pointer_is_only_while_a_preview_follows_it() {
        let mut painter = Painter::new(theme());
        let mut frame = frame("Fix", true);
        assert!(!painter.draw(&frame, 6, 0).contains(MOVES));
        frame.previews = true;
        assert!(painter.draw(&frame, 6, 0).contains(MOVES));
        assert_eq!(painter.draw(&frame, 6, 0), "");
        // An editor had the terminal in between, so it has to be asked again.
        painter.forget();
        assert!(painter.draw(&frame, 6, 0).contains(MOVES));
        frame.previews = false;
        let narrow = painter.draw(&frame, 6, 0);
        assert!(narrow.contains(CLICKS) && !narrow.contains(MOVES));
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
                Piece::Mark(Client::Claude),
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
        // The mark, the glow around the dot, both ends of the pill, and the bar.
        assert_eq!(
            shown,
            [(2, 3, 2), (4, 3, 3), (7, 3, 1), (12, 3, 1), (33, 3, 6)]
        );

        let still = Theme {
            motion: false,
            ..with_pictures()
        };
        assert_eq!(row(still).1.len(), 4);
        let few = Theme {
            depth: Depth::Few,
            ..with_pictures()
        };
        assert!(row(few).1.is_empty());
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
        assert_eq!(show(0, 0).1, 5);
        assert_eq!(show(0, 0).0, "");
        let (bytes, sent) = show(2, 0);
        assert_eq!(sent, 5, "nothing is sent again");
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
        assert_eq!((wall.sent, wall.places().len()), (10, 5));
        wall.play(&painter.close());
        assert!(wall.places().is_empty());
    }

    #[test]
    fn a_ripple_starts_at_the_text_cursor_and_goes_once_it_has_faded() {
        let mut painter = Painter::new(with_pictures());
        let mut wall = Wall::default();
        assert_eq!(painter.ripple(0), "", "there is no frame yet");
        wall.play(&painter.draw(&drawn(0), 12, 0));
        let bytes = painter.ripple(1_000);
        assert!(bytes.contains("v=2") && bytes.ends_with("\x1b[2;3H\x1b[?2026l"));
        wall.play(&bytes);
        assert_eq!(wall.places().len(), 6);
        // The list may change while it plays.
        wall.play(&painter.draw(&drawn(1), 12, 1_200));
        assert_eq!(wall.places().len(), 6);
        assert_eq!(
            painter.draw(&drawn(1), 12, 9_000),
            "",
            "it isn't worth a wake"
        );
        wall.play(&painter.draw(&drawn(2), 12, 9_000));
        assert_eq!(wall.places().len(), 5);

        let mut still = Painter::new(Theme {
            motion: false,
            ..with_pictures()
        });
        still.draw(&drawn(0), 12, 0);
        assert_eq!(still.ripple(0), "");
    }
}
