// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Where every row and every word goes. The painter and the taps read the same places, so a
//! tap always lands on the word that was drawn there.

use crate::columns::Wall;
use crate::curve::Slice;
use crate::defaults::REVIEW;
use crate::grid::Safe;
use crate::view::{Form, Ground, Join, Line, Mark, Piece, Stick, Tap, Tone, Which};
use std::iter::repeat_n;
use std::ops::Range;

/// Beyond this width the eye loses the row on the way to a number at the right.
const WIDEST: u16 = 100;

/// The cells of one column, and those of them that words use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Margins {
    /// The first cell. A pane with a single column starts at 0.
    pub from: u16,
    pub cols: u16,
    /// Where words start. The mark stands two cells before.
    pub left: u16,
    pub width: u16,
}

impl Margins {
    /// A pane with a single column. One cell stays empty at the right.
    pub fn of(cols: u16) -> Self {
        // A wider pane never has less room than a narrower one.
        let left = if cols <= 51 { 2 } else { 3 };
        Self {
            from: 0,
            cols,
            left,
            width: cols.saturating_sub(left + 1).min(WIDEST),
        }
    }

    /// A column that begins at this cell and has this much room for words.
    pub const fn around(from: u16, width: u16) -> Self {
        Self {
            from,
            cols: width + 4,
            left: from + 3,
            width,
        }
    }

    /// The nth of several columns that are as wide as this one, counted from 0.
    #[must_use]
    pub const fn column(self, nth: u16) -> Self {
        Self {
            from: self.from + nth * self.cols,
            left: self.left + nth * self.cols,
            ..self
        }
    }

    /// One column in the place of several that are as wide as this one.
    #[must_use]
    pub const fn over(self, columns: u16) -> Self {
        let cols = self.cols * columns;
        Self::around(self.from, cols - (self.cols - self.width))
    }

    pub const fn mark(&self) -> u16 {
        self.left - 2
    }

    /// The cell after the last one.
    pub const fn end(&self) -> u16 {
        self.from.saturating_add(self.cols)
    }

    /// The cells of a line that runs through the column, and of the shade behind a heading.
    pub fn across(&self) -> Range<u16> {
        self.from..self.end().min(self.left + self.width + 1)
    }

    /// The footer divider has equal margins on both sides.
    pub(crate) fn rule(&self) -> Range<u16> {
        self.left..self.across().end.saturating_sub(self.left - self.from)
    }

    fn holds(&self, col: u16) -> bool {
        (self.from..self.end()).contains(&col)
    }
}

/// What scrolls by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    /// The prompt and what stands under it.
    Main,
    /// The preview, or the detail opened in its place.
    Side,
    /// A session or mission grid. Each has its own scroll offset.
    Tiles,
}

/// A piece of a row, at its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    pub x: u16,
    pub width: u16,
    pub what: What,
    pub tap: Option<Tap>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Words(Safe, Tone),
    Bar { left: u8, tone: Tone },
    Curve(Slice),
    Mark(Mark),
    Switch { on: bool, tone: Tone },
    Keycap(Safe),
}

/// One row of a column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub region: Region,
    /// Rows from the top of the pane.
    pub y: u16,
    pub margins: Margins,
    pub which: Which,
    pub key: String,
    pub spots: Vec<Spot>,
    /// The column where the row's `left` starts.
    pub start: u16,
    /// The columns of its text: after a label that has a column of its own, and before what
    /// stands at the right end.
    pub text: Range<u16>,
    /// The column of the text cursor.
    pub cursor: Option<u16>,
    /// The columns of selected text. In the row with the cursor, it stands in for the cursor.
    pub selected: Option<Range<u16>>,
    pub marked: bool,
    pub edge: Option<char>,
    pub tap: Option<Tap>,
    pub asks: bool,
    pub review: Option<String>,
    pub more: bool,
    pub form: Form,
    pub lit: bool,
    pub join: Join,
    pub nth: Option<usize>,
    /// The rows out of view that its line goes on in. They have a number, but no place.
    pub beyond: Vec<Row>,
    pub ground: Ground,
    /// The ground lies behind the whole tile, also behind its marks.
    pub wide: bool,
    /// The preview shows more about what the row belongs to.
    pub shown: bool,
    pub cut: Cut,
}

/// What the edges of the list hide of an item that has room in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cut {
    /// Rows above are hidden. Scrolled to this row, the list shows the whole item.
    pub above: Option<usize>,
    /// Rows below are hidden. Scrolled to this row, the list ends with the item.
    pub below: Option<usize>,
    /// How many of its rows are hidden above, also when the item has no room.
    pub before: usize,
    /// Some words that an answer is about lie beyond an edge.
    pub missing: bool,
}

impl Cut {
    /// The list could show more of the item than it does.
    pub const fn hides(&self) -> bool {
        self.above.is_some() || self.below.is_some()
    }
}

impl Row {
    /// What the row belongs to. In the list and beside it, the same item has different rows.
    pub fn item(&self) -> (Region, Which, &str) {
        (self.region, self.which, &self.key)
    }

    pub fn is_settings_offer(&self) -> bool {
        self.which == Which::Usage
            && self.asks
            && [
                vapor_proto::settings::Setting::SummarizeSessions,
                vapor_proto::settings::Setting::LocalSummaries,
                vapor_proto::settings::Setting::QuestionHints,
            ]
            .iter()
            .any(|setting| self.key == setting.name())
    }

    /// Setup saves the list at its button. In Settings the switch itself sends the answer.
    /// Both need the whole sentence about readers and price in view.
    pub fn is_unread(&self) -> bool {
        self.cut.missing && (self.which == Which::Setup && !self.asks || self.is_settings_offer())
    }

    /// The cells of the shade behind the highlight and behind what the pointer is on. In the
    /// lists it runs from edge to edge. A tile with the highlight begins at the mark.
    pub fn shaded(&self, lit: bool) -> Range<u16> {
        match self.wide {
            true if lit => self.margins.mark()..self.around().end,
            true => self.around(),
            false => self.margins.across(),
        }
    }

    /// The cells of a tile. They go one cell beyond the words, as pills do.
    pub const fn around(&self) -> Range<u16> {
        let Margins { left, width, .. } = self.margins;
        left - 1..left + width + 1
    }

    /// The cells of the ground that a row brings. The words on it stand one cell further in
    /// on a tile, and two in the preview.
    pub const fn on_ground(&self) -> Range<u16> {
        let Margins { left, width, .. } = self.margins;
        match self.region {
            Region::Tiles => left + 1..left + width,
            Region::Main | Region::Side => left..left + width,
        }
    }
}

/// A frame is its rows, each at its own place. A pane with one column has them from the top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// The part of the main list that scrolls under the fixed rows.
    pub(crate) pages: Option<crate::controls::Pages>,
    pub cols: u16,
    pub rows: Vec<Row>,
    /// Where a line at the edge of a column shows which part of a longer list is in view: its
    /// cell, and its rows.
    pub thumbs: Vec<(u16, Range<u16>)>,
    /// The preview shows every row that an answer is about.
    pub whole: bool,
}

impl Frame {
    pub const fn empty(cols: u16) -> Self {
        Self {
            cols,
            rows: Vec::new(),
            thumbs: Vec::new(),
            whole: false,
            pages: None,
        }
    }

    /// Which rows belong to the item with the highlight. One shade lies behind all of them,
    /// also behind an empty row in the middle. A text field has the cursor instead.
    pub fn lit(&self) -> Vec<bool> {
        let mut lit = vec![false; self.rows.len()];
        let marked = |row: &Row| row.marked && row.cursor.is_none() && row.form == Form::Row;
        for (i, row) in self.rows.iter().enumerate().filter(|(_, row)| marked(row)) {
            lit[i] = true;
            if row.key.is_empty() {
                continue;
            }
            // In setup, the button belongs to the switch above it, because it is a yes to the
            // price that stands there. Only one of them has the highlight.
            let apart = row.which == Which::Setup;
            let same = |other: &Row| {
                let one = !other.spots.is_empty() && other.tap == row.tap;
                other.item() == row.item() && (one || !apart)
            };
            let first = self.rows.iter().position(same).unwrap_or(i);
            let last = self.rows.iter().rposition(same).unwrap_or(i);
            for (on, other) in lit.iter_mut().zip(&self.rows).take(last + 1).skip(first) {
                *on |= same(other) || other.key.is_empty();
            }
        }
        lit
    }

    /// The row that this cell belongs to.
    pub fn at(&self, col: u16, y: u16) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| r.y == y && r.margins.holds(col))
    }

    /// Puts rows under each other, from this row of the pane.
    fn fill(
        &mut self,
        region: Region,
        margins: Margins,
        top: u16,
        rows: impl IntoIterator<Item = (Placed, Cut)>,
        thumb: Range<usize>,
    ) {
        for (y, ((which, line), cut)) in (top..).zip(rows) {
            self.rows.push(Row {
                region,
                y,
                cut,
                ..fit(which, line, margins)
            });
        }
        if !thumb.is_empty() {
            let y = |row: usize| top + row as u16;
            let edge = margins.end().saturating_sub(1);
            self.thumbs.push((edge, y(thumb.start)..y(thumb.end)));
        }
    }

    /// The row below a standalone reader. It follows the actual viewport
    /// even after a drag leaves the keyboard highlight out of sight.
    pub(crate) fn page_controls(&mut self, which: Which, margins: Margins, y: u16) {
        if let Some(line) = self.pages.and_then(|p| p.controls(margins.width)) {
            self.fill(
                Region::Main,
                margins,
                y,
                [((which, line), Cut::default())],
                0..0,
            );
        }
    }

    /// Adds the preview in these rows of the screen. It scrolls by itself, and the highlight
    /// never goes there.
    pub fn beside(
        &mut self,
        margins: Margins,
        rows: Range<u16>,
        which: Which,
        lines: Vec<Line>,
        scroll: &mut Scroll,
    ) {
        let detail = which == Which::Missions && lines.iter().any(|l| l.marked);
        let quiet = |line: Line| Line {
            marked: detail && line.marked,
            cursor: None,
            selected: None,
            ..line
        };
        let asks = lines.iter().filter(|line| line.asks).count();
        let list = lines.into_iter().map(|l| (which, quiet(l))).collect();
        scroll.free |= !detail;
        let Viewport { list, thumb, .. } = view(list, rows.len(), true, scroll);
        let first = self.rows.len();
        self.fill(Region::Side, margins, rows.start, list, thumb);
        self.whole = self.rows[first..].iter().filter(|row| row.asks).count() == asks;
    }

    /// Adds the tiles, each at its place, in these rows of the screen, and what stands above
    /// them, which doesn't scroll. `at` is the item with the highlight.
    pub fn tiles(
        &mut self,
        (which, first, area, rows): (Which, Margins, u16, Range<u16>),
        (above, wall): (Vec<(Margins, Line)>, &Wall),
        at: Option<&str>,
        scroll: &mut Scroll,
        mut tile: impl FnMut(&str, u16) -> Vec<Line>,
    ) {
        let mut put = |margins, y, line, wide, cut| {
            let row = fit(which, line, margins);
            self.rows.push(Row {
                region: Region::Tiles,
                y,
                wide,
                cut,
                ..row
            });
        };
        for (y, (margins, line)) in (area..rows.start.min(rows.end)).zip(above) {
            put(margins, y, line, false, Cut::default());
        }
        let room = rows.len();
        if !scroll.free
            && let Some(place) = at.and_then(|key| wall.find(key))
        {
            // With the row above it, which may have the name of its group.
            let most = place.top.saturating_sub(usize::from(room > place.rows));
            let least = (place.top + place.rows).saturating_sub(room);
            scroll.offset = scroll.offset.max(least).min(most);
        }
        scroll.offset = scroll.offset.min(wall.rows.saturating_sub(room));
        let (start, end) = (scroll.offset, scroll.offset + room);
        let y = |row: usize| {
            (start..end)
                .contains(&row)
                .then(|| rows.start + (row - start) as u16)
        };
        for (column, row, name) in &wall.names {
            if let Some(y) = y(*row) {
                put(
                    first.column(*column),
                    y,
                    name.clone(),
                    false,
                    Cut::default(),
                );
            }
        }
        for place in &wall.places {
            let last = place.top + place.rows;
            if last <= start || place.top >= end {
                continue;
            }
            let fits = place.rows < room;
            let cut = Cut {
                above: (fits && place.top < start).then(|| place.top.saturating_sub(1)),
                below: (fits && last > end).then(|| last - room),
                before: start.saturating_sub(place.top),
                missing: false,
            };
            let lines = match &place.name {
                Some(name) => vec![name.clone()],
                None => tile(&place.key, place.rows as u16),
            };
            // The tile's rows share a target. Space below a shorter item,
            // such as the closed session count, belongs to the background.
            let whole = lines.first().and_then(|line| line.tap.clone());
            let lines = lines.into_iter().take(place.rows).enumerate();
            let line = |(nth, line): (usize, Line)| Line {
                key: place.key.clone(),
                marked: nth == 0 && at == Some(place.key.as_str()),
                tap: line.tap.or_else(|| whole.clone()),
                nth: Some(nth),
                ..line
            };
            let mut lines: Vec<_> = lines.map(line).collect();
            let shown = start.saturating_sub(place.top)..lines.len().min(end - place.top);
            let ends = beyond(&shown, lines.len(), |nth| lines[nth].clone());
            complete(lines.get_mut(shown).into_iter().flatten(), ends);
            for (row, line) in (place.top..).zip(lines) {
                if let Some(y) = y(row) {
                    put(first.column(place.column), y, line, place.rows <= LOW, cut);
                }
            }
        }
        let thumb = thumb(room, start, wall.rows);
        if !thumb.is_empty() {
            let edge = self.cols.saturating_sub(1);
            let y = |row: usize| rows.start + row as u16;
            self.thumbs.push((edge, y(thumb.start)..y(thumb.end)));
        }
    }

    /// Adds a row that stands under a column and doesn't scroll.
    pub fn foot(&mut self, region: Region, margins: Margins, y: u16, (which, line): (Which, Line)) {
        self.rows.push(Row {
            region,
            y,
            ..fit(which, line, margins)
        });
    }

    /// The row with the focus mark: the one with the text cursor, or else the highlight.
    pub fn main(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| r.cursor.is_some())
            .or_else(|| self.rows.iter().position(|r| r.marked))
    }

    /// Enter acts on a search result. The cursor stays in the search field even
    /// when the selected tile is out of view and Enter has no target.
    pub fn target(&self) -> Option<usize> {
        self.rows.iter().rposition(|row| match row.region {
            Region::Tiles => row.marked && row.cursor.is_none(),
            _ => row.marked || row.cursor.is_some(),
        })
    }
}

/// A tile with at most this many rows has no room for a ground of its own under the title.
const LOW: usize = 4;

/// Words to press, or chosen ones, with one space on each side are the inside of a pill. The
/// space hangs into the margin, so that the words line up with the rows around them.
fn padded(piece: Option<&Spot>) -> bool {
    piece.is_some_and(|spot| match &spot.what {
        What::Words(text, tone) => {
            is_pill(text.as_str()) && (spot.tap.is_some() || *tone == Tone::On)
        }
        _ => false,
    })
}

/// Whether the words have the space around them that a pill needs.
pub(crate) fn is_pill(text: &str) -> bool {
    text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty()
}

fn spots(pieces: Vec<Piece>) -> Vec<Spot> {
    pieces
        .into_iter()
        .map(|piece| {
            let (what, width, tap) = match piece {
                Piece::Text { text, tone, tap } => {
                    let text = Safe::new(&text);
                    let width = text.width();
                    (What::Words(text, tone), width, tap)
                }
                Piece::Bar { left, cells, tone } => {
                    (What::Bar { left, tone }, usize::from(cells), None)
                }
                Piece::Curve(slice) => {
                    let width = usize::from(slice.cells);
                    (What::Curve(slice), width, None)
                }
                Piece::Mark(mark) => (What::Mark(mark), mark.cells().into(), None),
                Piece::Switch { on, tone, tap } => (What::Switch { on, tone }, 4, tap),
                Piece::Keycap(label) => {
                    let label = Safe::new(&label);
                    let width = label.width() + 2;
                    (What::Keycap(label), width, None)
                }
            };
            Spot {
                x: 0,
                width: u16::try_from(width).unwrap_or(u16::MAX),
                what,
                tap,
            }
        })
        .collect()
}

fn width(spots: &[Spot]) -> usize {
    spots.iter().map(|s| usize::from(s.width)).sum()
}

/// Shortens the pieces to `room` cells, with an ellipsis where something is missing.
fn shorten(spots: &mut Vec<Spot>, room: usize) {
    if width(spots) <= room {
        return;
    }
    let mut used = 0;
    let mut kept = Vec::new();
    for mut spot in spots.drain(..) {
        // One cell stays free for the ellipsis.
        if used + usize::from(spot.width) < room {
            used += usize::from(spot.width);
            kept.push(spot);
            continue;
        }
        let (text, tone) = match &spot.what {
            What::Words(text, tone) => (text.as_str(), *tone),
            What::Bar { .. }
            | What::Curve(_)
            | What::Mark(_)
            | What::Switch { .. }
            | What::Keycap(_) => ("", Tone::Dim),
        };
        let text = Safe::new(&format!("{text}…")).cut(room - used);
        spot.width = u16::try_from(text.width()).unwrap_or(0);
        spot.what = What::Words(text, tone);
        if spot.width > 0 {
            kept.push(spot);
        }
        break;
    }
    *spots = kept;
}

fn fit(which: Which, line: Line, margins: Margins) -> Row {
    let mut left = spots(line.left);
    let mut right = spots(line.right);
    let (from, edge) = {
        let Range { start, end } = margins.across();
        let (from, edge) = match line.form {
            Form::Row => (margins.left, margins.left + margins.width),
            Form::Rule => (margins.left, margins.rule().end),
            Form::Title | Form::Foot => (start + 1, end.saturating_sub(1)),
        };
        (usize::from(from), usize::from(edge.max(from)))
    };
    // A piece of the line stands between the words of a heading.
    let across = usize::from(line.form == Form::Rule);
    let indent = usize::from(line.indent).min(edge - from);
    let start = from + indent - usize::from(padded(left.first()));
    // The first words of the left side matter more than the last ones of the right.
    let least = width(&left).min(8);
    let end = edge + usize::from(padded(right.last()));
    let mut remaining = width(&right);
    let mut skip = 0;
    let right_at = loop {
        let Some(first) = right.get(skip) else {
            let end = edge + usize::from(padded(left.last()));
            shorten(&mut left, end.saturating_sub(start));
            break end;
        };
        let gap = if left.is_empty() {
            0
        } else {
            2 + across - usize::from(padded(Some(first)))
        };
        let blank = matches!(&first.what, What::Words(t, _) if t.as_str().trim().is_empty());
        let at = end.saturating_sub(remaining);
        if at >= start + least + gap && !(blank && first.tap.is_none()) {
            shorten(&mut left, at - gap - start);
            break at;
        }
        remaining -= usize::from(first.width);
        skip += 1;
    };
    right.drain(..skip);
    for (side, at) in [(&mut left, start), (&mut right, right_at)] {
        let mut x = at;
        for spot in side {
            spot.x = u16::try_from(x).unwrap_or(u16::MAX);
            x += usize::from(spot.width);
        }
    }
    let start = start as u16;
    let ends = right.first().map_or(u16::MAX, |spot| spot.x);
    let begins = match line.label {
        0 => start,
        label => left.get(label).map_or(ends, |spot| spot.x),
    };
    left.append(&mut right);
    // The text cursor can stand after the last letter.
    let last = margins.end().saturating_sub(1);
    Row {
        region: Region::Main,
        y: 0,
        margins,
        which,
        key: line.key,
        spots: left,
        start,
        text: begins.min(ends)..ends,
        cursor: line.cursor.map(|c| start.saturating_add(c).min(last)),
        selected: line.selected.map(|cells| {
            let at = |cell: u16| start.saturating_add(cell).min(margins.end());
            at(cells.start)..at(cells.end)
        }),
        marked: line.marked,
        edge: line.edge,
        tap: line.tap,
        asks: line.asks,
        review: line.review,
        more: line.more,
        form: line.form,
        lit: line.lit,
        join: line.join,
        nth: line.nth,
        beyond: Vec::from_iter(
            line.beyond
                .into_iter()
                .map(|line| fit(which, line, margins)),
        ),
        ground: line.ground,
        wide: false,
        shown: false,
        cut: Cut::default(),
    }
}

/// How far the rows under the prompt are scrolled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scroll {
    /// Rows out of view above the first one.
    pub offset: usize,
    /// The wheel or a tap chose this place. The next key brings the highlight into view.
    pub free: bool,
    /// The item that was tapped, and the row where it began, counted from the top of the pane
    /// and from the first row of the list. What opens there pushes the rows after it down.
    pub tapped: Option<(Which, String, usize)>,
}

impl Scroll {
    /// Follows the highlight again. Says whether the wheel or a tap had chosen the place.
    pub fn follow(&mut self) -> bool {
        self.tapped = None;
        std::mem::take(&mut self.free)
    }
}

/// What goes on screen, from top to bottom.
#[derive(Debug, Clone, Default)]
pub struct Stack {
    /// The prompt and the choice line. They always stay.
    pub head: Vec<Line>,
    /// The rows under the choice line that belong to the prompt.
    pub board: Vec<Line>,
    pub parts: Vec<(Which, Vec<Line>)>,
    /// One part is open and has the rest of the screen, so its headings stay in place.
    pub open: bool,
    /// Headings take three rows, and an empty one stands above each of them.
    pub tall: bool,
    /// This many parts at the end stand at the bottom, as long as there is room above them.
    pub low: usize,
    /// While a list is open, leave this much space above the lower parts.
    pub space: Option<usize>,
}

type Placed = (Which, Line);

/// Whether these rows begin with a line, which sets them apart from what stands above.
fn is_headed(lines: &[Line]) -> bool {
    lines.first().is_some_and(|line| line.form != Form::Row)
}

/// Empty rows above a part.
pub fn gap(lines: &[Line], tall: bool) -> usize {
    usize::from(tall || !is_headed(lines))
}

/// The rows of a part without the empty ones around them.
pub fn trim(mut lines: Vec<Line>) -> Vec<Line> {
    while lines.last().is_some_and(is_blank) {
        lines.pop();
    }
    let first = lines.iter().take_while(|line| is_blank(line)).count();
    lines.drain(..first);
    lines
}

pub fn is_blank(line: &Line) -> bool {
    line.left.is_empty()
        && line.right.is_empty()
        && line.edge.is_none()
        && line.cursor.is_none()
        && line.tap.is_none()
        && line.ground == Ground::None
        && line.form == Form::Row
        && !line.marked
}

impl Stack {
    /// Count the rows as they will stand, including the gaps but excluding the spare rows
    /// above the lower parts. Keep the open list at its old height when there is room.
    pub fn measure(&mut self, list: Which, at: Option<usize>) -> usize {
        let board = self.board.iter().rposition(|l| !is_blank(l));
        let first = usize::from(!is_headed(&self.head));
        let mut rows = first + self.head.len() + board.map_or(0, |i| i + 1);
        let low = self.parts.len().saturating_sub(self.low);
        for (i, (which, lines)) in self.parts.iter_mut().enumerate() {
            *lines = trim(std::mem::take(lines));
            if lines.is_empty() {
                continue;
            }
            rows += gap(lines, self.tall);
            if i >= low && *which == list {
                self.space = at.map(|at| at.saturating_sub(rows));
            }
            rows += lines.len();
        }
        rows
    }

    /// Lays it out in a pane with a single column.
    pub fn place(self, cols: u16, rows: u16, scroll: &mut Scroll) -> Frame {
        self.place_in(Margins::of(cols), rows, scroll)
    }

    pub fn place_in(self, margins: Margins, rows: u16, scroll: &mut Scroll) -> Frame {
        let rows = usize::from(rows);
        let blank = |which| (which, Line::blank());
        let mut top: Vec<Placed> = Vec::new();
        // A heading begins in the first row.
        if !is_headed(&self.head) {
            top.push(blank(Which::Prompt));
        }
        top.extend(self.head.into_iter().map(|l| (Which::Prompt, l)));
        let mut list: Vec<Placed> = Vec::new();
        let ends = self.board.iter().rposition(|line| !is_blank(line));
        let board = self.board.into_iter().take(ends.map_or(0, |last| last + 1));
        list.extend(board.map(|l| (Which::Prompt, l)));
        let low = self.parts.len().saturating_sub(self.low);
        let mut low_from = None;
        for (nth, (which, lines)) in self.parts.into_iter().enumerate() {
            let lines = trim(lines);
            if !lines.is_empty() {
                if nth >= low {
                    low_from = low_from.or(Some((list.len(), which)));
                }
                list.extend(repeat_n(blank(which), gap(&lines, self.tall)));
                list.extend(lines.into_iter().map(|l| (which, l)));
            }
        }
        let mut free = 0;
        if let Some((from, which)) = low_from {
            free = rows.saturating_sub(top.len() + list.len());
            if let Some(space) = self.space {
                free = space.min(rows.saturating_sub(top.len() + list.len()));
            } else if let Some((what, key, y)) = &scroll.tapped
                && let Some(first) = list.iter().position(|(w, l)| (w, &l.key) == (what, key))
                && first >= from
                && let Some(kept) = y.checked_sub(top.len() + first)
            {
                // It stays where it was, unless its end would leave the pane.
                let (_, last) = item(&list, first);
                free = kept.min(rows.saturating_sub(top.len() + last + 1));
            }
            list.splice(from..from, repeat_n(blank(which), free));
        }
        // The space under the choice line doesn't scroll away.
        if list.first().is_some_and(|(_, l)| is_blank(l)) {
            top.push((Which::Prompt, list.remove(0).1));
        }

        let narrow = margins.cols <= 50;
        // A short pane that is wide has no use for blank rows. A narrow one needs them for
        // thumbs, and so does an open list, whose groups would run together.
        let least = if narrow || self.open {
            list.len().min(6)
        } else {
            list.len()
        };
        // Where rows are to spare, nothing has to move together.
        let mut over = match free {
            0 => (top.len() + least).saturating_sub(rows),
            _ => 0,
        };
        // Without the space after the board, the next part would read as more of it.
        let ends_board = |rows: &[Placed], i: usize| {
            rows[i].0 != Which::Prompt && i > 0 && rows[i - 1].0 == Which::Prompt
        };
        for (rows, may) in [(&mut list, !narrow && !self.open), (&mut top, true)] {
            while over > 0 && may {
                let spare = |i: &usize| is_blank(&rows[*i].1) && !ends_board(rows, *i);
                let Some(i) = (0..rows.len()).rev().find(spare) else {
                    break;
                };
                rows.remove(i);
                over -= 1;
            }
        }

        // Whatever stands under the prompt, the highlight stays in view.
        let kept = highlight(&list).map_or(0, |_| list.len().min(4));
        let most = rows.saturating_sub(kept).max(rows.min(2));
        // So do the row that somebody types in and a question about a default, which needs its
        // buttons. The rows above them go first.
        let stays = |(_, line): &&Placed| line.cursor.is_some() || line.key.starts_with(REVIEW);
        while top.len() > most {
            let stay = top.iter().rev().take_while(stays).count();
            let last = top.len() - 1;
            top.remove(last.checked_sub(stay).unwrap_or(last));
        }
        let above = top.len();
        let Viewport { list, thumb, pages } = view(list, rows - above, self.open, scroll);
        let whole = top.into_iter().map(|row| (row, Cut::default()));
        let mut frame = Frame::empty(margins.end());
        frame.pages = pages;
        frame.fill(Region::Main, margins, 0, whole, 0..0);
        frame.fill(Region::Main, margins, above as u16, list, thumb);
        frame
    }
}

/// One part by itself, from the first row on, as it stands below a session. Its pinned rows stay
/// in view.
pub(crate) fn alone(
    which: Which,
    lines: Vec<Line>,
    margins: Margins,
    rows: u16,
    scroll: &mut Scroll,
) -> Frame {
    let list = lines.into_iter().map(|line| (which, line)).collect();
    let Viewport { list, thumb, pages } = view(list, rows.into(), true, scroll);
    let mut frame = Frame::empty(margins.end());
    frame.pages = pages;
    frame.fill(Region::Main, margins, 0, list, thumb);
    frame
}

/// A fixed heading over a read-only document. A wheel step need only
/// copy the visible lines, even in a long chapter or a mission log.
pub(crate) fn reader(
    which: Which,
    head: Line,
    lines: &[Line],
    margins: Margins,
    room: usize,
    at: usize,
) -> Frame {
    let mut frame = Frame::empty(margins.end());
    let visible = lines[at..].iter().take(room).cloned();
    let rows = std::iter::once(head)
        .chain(visible)
        .map(|line| ((which, line), Cut::default()));
    let track = thumb(room, at, lines.len());
    frame.fill(
        Region::Main,
        margins,
        0,
        rows,
        1 + track.start..1 + track.end,
    );
    frame
}

/// The rows of the list that are in view, and which of them have the line at the edge.
struct Viewport {
    list: Vec<(Placed, Cut)>,
    thumb: Range<usize>,
    pages: Option<crate::controls::Pages>,
}

fn view(list: Vec<Placed>, room: usize, open: bool, scroll: &mut Scroll) -> Viewport {
    let (top, mut list): (Vec<_>, Vec<_>) = list
        .into_iter()
        .partition(|(_, l)| open && l.stick == Stick::Top);
    for (nth, (_, line)) in list.iter_mut().enumerate() {
        line.nth = Some(nth);
    }
    let whole = top.into_iter().map(|row| (row, Cut::default()));
    let mut shown: Vec<_> = whole.take(room).collect();
    let room = room - shown.len();
    let is_heading = |(_, line): &Placed| open && room > 1 && line.stick == Stick::Heading;
    let mark = highlight(&list).filter(|_| !scroll.free || scroll.tapped.is_some());
    if let Some(mut mark) = mark {
        let (first, last) = item(&list, mark);
        let heading = usize::from(list[..first].iter().any(is_heading));
        let available = room.saturating_sub(heading);
        // A long detail can fit its title or the selected button. Keep the
        // button in view and give Enter the same item as the visible mark.
        if !scroll.free
            && last - first >= available
            && list[mark].1.marked
            && list[mark].1.cursor.is_none()
            && let Some(row) = crate::controls::ChoiceRows::row_to_show(
                list[first..=last].iter().map(|(_, line)| line),
                scroll.offset <= first.saturating_sub(heading),
                available,
            )
        {
            list[mark].1.marked = false;
            mark = first + row;
            list[mark].1.marked = true;
        }
        // Leave context above a detail only if its last row stays in view.
        let margin = if room >= 10 && !scroll.free {
            available.saturating_sub(last - first + 1).min(2)
        } else {
            0
        };
        let most = first.saturating_sub(margin + heading);
        let least = (last + 1 + margin).saturating_sub(room);
        let mut at = scroll.offset.max(least).min(most);
        if !scroll.free {
            // Start with a whole item, so that no summary stands there without its title.
            while at < most && continues(&list, at + heading) {
                at += 1;
            }
            // Of an item that is too tall, the row with the highlight matters most.
            scroll.offset = at.max((mark + 1).saturating_sub(room));
        } else if least <= most {
            // The rows under a finger move only as far as they must to show all of the item.
            scroll.offset = at;
        } else if list[mark].1.cursor.is_some()
            && let Some((which, key, _)) = &scroll.tapped
            && (which, key) == (&list[mark].0, &list[mark].1.key)
        {
            // [screen.tap] The item is taller than the pane. Keep the cursor
            // of the field that opened under the tap in view.
            scroll.offset = scroll
                .offset
                .max((mark + 1).saturating_sub(room))
                .min(mark.saturating_sub(heading));
        }
    } else if !(scroll.free || open) {
        scroll.offset = 0;
    }
    scroll.offset = scroll.offset.min(list.len().saturating_sub(room));
    let at = scroll.offset;
    // A blank tap target can separate two rows under the same heading.
    // Leave the gap alone when the next visible item starts another group.
    let heading = list[..at]
        .iter()
        .rposition(is_heading)
        .filter(|&i| {
            list[at..]
                .iter()
                .take(room)
                .find(|(_, line)| !is_blank(line))
                .is_some_and(|(part, line)| *part == list[i].0 && line.stick != Stick::Heading)
        })
        .map(|i| list[i].clone());
    let (start, end) = (at + usize::from(heading.is_some()), at + room);
    let named = list.iter().position(is_heading);
    let cut = |i: usize| {
        let (first, last) = item(&list, i);
        // The name of its group takes the row above it.
        let from = first.saturating_sub(usize::from(named.is_some_and(|name| name < first)));
        let fits = last < from + room;
        let asks = |(_, line): &Placed| line.asks;
        Cut {
            above: (fits && first < start).then_some(from),
            below: (fits && last >= end).then(|| last + 1 - room),
            before: start.saturating_sub(first),
            missing: first < start && list[first..start].iter().any(asks)
                || last >= end && list[end..=last].iter().any(asks),
        }
    };
    let cuts: Vec<_> = (at..end.min(list.len())).map(cut).collect();
    let from = shown.len();
    let thumb = match thumb(room, at, list.len()) {
        none if none.is_empty() => none,
        thumb => from + thumb.start..from + thumb.end,
    };
    let pages = crate::controls::Pages::new(list.len(), room, at);
    let text = start..end.min(list.len());
    let ends = beyond(&text, list.len(), |nth| list[nth].1.clone());
    let lines = list.get_mut(text).into_iter().flatten();
    complete(lines.map(|(_, line)| line), ends);
    shown.extend(list.into_iter().skip(at).zip(cuts));
    if let Some(mut heading) = heading {
        heading.1.nth = None;
        shown[from] = (heading, Cut::default());
    }
    Viewport {
        list: shown,
        thumb,
        pages,
    }
}

/// A line is followed so many rows out of view. Whoever selects all of it gets no more.
const BEYOND: usize = 500;

/// The rows out of view that the lines at both ends of the `shown` rows go on in. `line` makes a
/// row, with its number.
pub(crate) fn beyond(
    shown: &Range<usize>,
    all: usize,
    line: impl Fn(usize) -> Line,
) -> [Vec<Line>; 2] {
    if shown.is_empty() {
        return Default::default();
    }
    let goes_on = |nth: &usize| line(*nth).join != Join::Line;
    let least = shown.start.saturating_sub(BEYOND);
    let first = (least + 1..=shown.start).rev().take_while(goes_on).last();
    let last = (shown.end..all.min(shown.end + BEYOND))
        .take_while(goes_on)
        .last();
    let above = first.map_or(shown.start, |nth| nth - 1)..shown.start;
    let below = shown.end..last.map_or(shown.end, |nth| nth + 1);
    [above, below].map(|rows| rows.map(&line).collect())
}

/// Gives them to the first and the last one of those rows. So whatever moves or drops a row takes
/// them along.
pub(crate) fn complete<'a>(
    mut shown: impl Iterator<Item = &'a mut Line>,
    [above, below]: [Vec<Line>; 2],
) {
    if let Some(first) = shown.next() {
        first.beyond = above;
        shown.last().unwrap_or(first).beyond.extend(below);
    }
}

/// The rows of a text that are in view, each with its number. `line` makes one of them.
pub(crate) fn text(
    offset: usize,
    room: usize,
    all: usize,
    line: impl Fn(usize) -> Line,
) -> Vec<Line> {
    let line = |nth| Line {
        nth: Some(nth),
        ..line(nth)
    };
    let shown = offset..all.min(offset + room);
    let mut lines: Vec<_> = shown.clone().map(line).collect();
    complete(lines.iter_mut(), beyond(&shown, all, line));
    lines
}

/// Which of `room` rows show, as a line, that they are only a part of `all`. There are none
/// when all of them are in view.
fn thumb(room: usize, offset: usize, all: usize) -> Range<usize> {
    let hidden = all.saturating_sub(room);
    if hidden == 0 || room == 0 {
        return 0..0;
    }
    let long = (room * room / all).max(1);
    let start = offset * (room - long) / hidden;
    start..start + long
}

/// This row belongs to the same item as the one above it.
fn continues(list: &[Placed], at: usize) -> bool {
    let key = |i: usize| list.get(i).map(|(which, line)| (which, &line.key));
    key(at).is_some_and(|(_, key)| !key.is_empty()) && at > 0 && key(at) == key(at - 1)
}

/// The row to keep in view: the one with the text cursor, the highlight, or the highlighted
/// model.
fn highlight(list: &[Placed]) -> Option<usize> {
    let on = |l: &Line| {
        l.left
            .iter()
            .any(|p| matches!(p, Piece::Text { tone: Tone::On, .. }))
    };
    list.iter()
        .position(|(_, l)| l.cursor.is_some())
        .or_else(|| list.iter().position(|(_, l)| l.marked))
        .or_else(|| list.iter().position(|(_, l)| on(l)))
}

/// The first and last row of the item that this row belongs to.
fn item(list: &[Placed], at: usize) -> (usize, usize) {
    let first = (0..=at).rev().find(|i| !continues(list, *i));
    let last = (at..list.len()).find(|i| !continues(list, i + 1));
    (first.unwrap_or(at), last.unwrap_or(at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::Height;
    use crate::view::Group;
    use proptest::prelude::*;
    use std::collections::HashMap;
    use vapor_proto::home::Client;

    fn words(text: &str) -> Piece {
        Piece::new(Tone::Text, text)
    }

    /// The row as it looks on a pane this wide, with `|` at both sides.
    fn drawn(line: Line, cols: u16) -> String {
        let row = fit(Which::Queue, line, Margins::of(cols));
        let mut cells = vec![' '; usize::from(cols)];
        for spot in &row.spots {
            let What::Words(text, _) = &spot.what else {
                continue;
            };
            for (i, c) in text.as_str().chars().enumerate() {
                cells[usize::from(spot.x) + i] = c;
            }
        }
        format!("|{}|", cells.into_iter().collect::<String>())
    }

    // [screen.select]
    #[test]
    fn rows_out_of_view_come_with_the_line_that_goes_on_in_them() {
        use Join::{Line as New, Space, Word};
        let joins = [New, Space, Space, New, Word, Word, New, New];
        let line = |nth: usize| Line::new("", vec![words("row")]).joined(joins[nth]);
        let line = |nth| Line {
            nth: Some(nth),
            ..line(nth)
        };
        let numbers = |rows: &[Line]| rows.iter().map(|row| row.nth.unwrap()).collect::<Vec<_>>();
        for (shown, above, below) in [
            (0..8, vec![], vec![]),
            (0..3, vec![], vec![]),
            (3..6, vec![], vec![]),
            (7..8, vec![], vec![]),
            (4..4, vec![], vec![]),
            (0..1, vec![], vec![1, 2]),
            (1..2, vec![0], vec![2]),
            (2..5, vec![0, 1], vec![5]),
            (5..7, vec![3, 4], vec![]),
        ] {
            let ends = beyond(&shown, joins.len(), line);
            assert_eq!(
                ends.map(|rows| numbers(&rows)),
                [above.clone(), below.clone()],
                "{shown:?}"
            );
            // The rows at the ends take them along. In one row alone, both are there.
            let mut rows: Vec<_> = shown.clone().map(line).collect();
            complete(rows.iter_mut(), beyond(&shown, joins.len(), line));
            let taken = rows.iter().map(|row| numbers(&row.beyond));
            let taken: Vec<_> = taken.filter(|taken| !taken.is_empty()).collect();
            let both = [above, below].into_iter().filter(|rows| !rows.is_empty());
            let wanted = if rows.len() == 1 {
                let both: Vec<_> = both.flatten().collect();
                Vec::from_iter((!both.is_empty()).then_some(both))
            } else {
                both.collect()
            };
            assert_eq!(taken, wanted, "{shown:?}");
            assert_eq!(text(shown.start, shown.len(), joins.len(), line), rows);
        }
        // A line can be a megabyte long, and each frame looks for its ends.
        let line = |nth| Line {
            nth: Some(nth),
            ..Line::new("", vec![words("row")]).joined(Space)
        };
        let [above, below] = beyond(&(1_000..1_010), 9_000, line);
        assert_eq!((above.len(), below.len()), (BEYOND, BEYOND));
        assert_eq!(
            (above[BEYOND - 1].nth, below[0].nth),
            (Some(999), Some(1_010))
        );
    }

    #[test]
    fn rows_line_up_with_the_drawings() {
        let choice = || Line::new("", vec![words("Claude  Opus  high")]).right(vec![words("api")]);
        assert_eq!(
            drawn(choice(), 40),
            "|  Claude  Opus  high                api |"
        );
        assert_eq!(
            drawn(choice(), 60),
            "|   Claude  Opus  high                                   api |"
        );
        let press = |text| Piece::tap(Tone::Text, text, "it");
        let answers = Line::new("", vec![press(" Allow once ")]).right(vec![press(" Open ")]);
        assert_eq!(
            drawn(answers.clone(), 40),
            "|  Allow once                       Open |"
        );
        assert_eq!(
            fit(Which::Queue, answers, Margins::of(40)).spots[0].x,
            1,
            "the padding hangs into the margin"
        );
        let time = Line::new("", vec![words(" 3:09pm "), words("Fix the race")]);
        assert_eq!(
            drawn(time, 40),
            "|   3:09pm Fix the race                  |",
            "a time in a column isn't a pill"
        );
    }

    #[test]
    fn the_left_side_is_cut_first_and_keeps_its_first_words() {
        let line = |title: &str| {
            Line::new("", vec![words("● "), words(title)]).right(vec![
                words("Sol high"),
                words("    "),
                words("4m"),
            ])
        };
        assert_eq!(
            drawn(line("Rotate the signing keys"), 40),
            "|  ● Rotate the signing…  Sol high    4m |"
        );
        assert_eq!(
            drawn(line("Rotate the signing keys"), 20),
            "|  ● Rotate the…  4m |"
        );
        assert_eq!(drawn(line("Rotate"), 20), "|  ● Rotate       4m |");
    }

    #[test]
    fn a_long_right_side_keeps_the_last_pieces_in_place() {
        let line = |count| {
            let mut right = vec![words("x"); count];
            right.extend([words("  "), words("4m")]);
            Line::new("", vec![words("Task")]).right(right)
        };
        assert_eq!(drawn(line(4096), 40), drawn(line(27), 40));
    }

    #[test]
    fn a_wider_pane_never_has_less_room() {
        for cols in 1..200 {
            let (a, b) = (Margins::of(cols), Margins::of(cols + 1));
            assert!(a.width <= b.width, "{cols}");
            assert!(a.width == 0 || a.left + a.width < cols, "{cols}");
        }
        assert_eq!(Margins::of(40).width, 37);
        assert_eq!(Margins::of(54).width, 50);
        assert_eq!(Margins::of(200).width, 100);
        // A line runs through all of a pane, and in a very wide one as far as the words go.
        assert_eq!(Margins::of(40).across(), 0..40);
        assert_eq!(Margins::of(54).across(), 0..54);
        assert_eq!(Margins::of(200).across(), 0..104);
        assert_eq!(Margins::around(60, 40).across(), 60..104);
    }

    fn lines(key: &str, texts: &[&str]) -> Vec<Line> {
        texts
            .iter()
            .map(|t| {
                if t.is_empty() {
                    Line::blank()
                } else {
                    Line::new(key, vec![words(t)])
                }
            })
            .collect()
    }

    fn shown(frame: &Frame) -> Vec<String> {
        frame
            .rows
            .iter()
            .map(|r| {
                r.spots
                    .iter()
                    .map(|s| match &s.what {
                        What::Words(t, _) => t.as_str(),
                        _ => "",
                    })
                    .collect()
            })
            .collect()
    }

    fn busy() -> Stack {
        Stack {
            head: lines("", &["prompt", "", "choice"]),
            parts: vec![
                (
                    Which::Queue,
                    lines("n1", &["title", "request", "answers", "", "more"]),
                ),
                (Which::Sessions, Vec::new()),
                (Which::Missions, lines("", &["missions"])),
                (Which::Usage, lines("", &["outlook", "", "one", "two"])),
            ],
            ..Stack::default()
        }
    }

    #[test]
    fn a_short_wide_pane_loses_its_blank_rows_from_the_bottom() {
        let rows = |cols, rows| shown(&busy().place(cols, rows, &mut Scroll::default()));
        assert_eq!(
            rows(80, 20),
            [
                "", "prompt", "", "choice", "", "title", "request", "answers", "", "more", "",
                "missions", "", "outlook", "", "one", "two"
            ]
        );
        assert_eq!(
            rows(80, 14),
            [
                "", "prompt", "", "choice", "", "title", "request", "answers", "", "more",
                "missions", "outlook", "one", "two"
            ]
        );
        assert_eq!(
            rows(80, 8),
            [
                "prompt", "choice", "title", "request", "answers", "more", "missions", "outlook"
            ]
        );
        // However many blank rows a part ends with, one stands before the next.
        let gap = |ends: &[&str]| {
            let stack = Stack {
                head: lines("", &["prompt"]),
                board: lines("", ends),
                ..busy()
            };
            shown(&stack.place(80, 30, &mut Scroll::default()))[2..6].to_vec()
        };
        assert_eq!(gap(&["Folder", "", ""]), gap(&["Folder"]));
        assert_eq!(gap(&["Folder"]), ["Folder", "", "title", "request"]);
        // That one is the last to go, or the next part would read as more of the board.
        let stack = Stack {
            head: lines("", &["prompt"]),
            board: lines("", &["Folder"]),
            ..busy()
        };
        let short = shown(&stack.place(80, 11, &mut Scroll::default()));
        assert_eq!(short[..4], ["prompt", "Folder", "", "title"]);
        // A narrow pane keeps them for thumbs, and the end runs off the bottom.
        assert_eq!(
            rows(40, 12),
            [
                "", "prompt", "", "choice", "", "title", "request", "answers", "", "more", "",
                "missions"
            ]
        );
    }

    /// The wheel has left it there.
    fn freely(offset: usize) -> Scroll {
        Scroll {
            offset,
            free: true,
            tapped: None,
        }
    }

    fn sessions() -> Stack {
        let mut rows = lines("", &["count", "search", "", "Vapor"]);
        rows[0].stick = Stick::Top;
        rows[1].stick = Stick::Top;
        rows[3].stick = Stick::Heading;
        for i in 0..6 {
            rows.extend(lines(&format!("v{i}"), &[&format!("v{i}"), "summary"]));
        }
        rows.extend(lines("", &["", "api"]));
        rows.last_mut().unwrap().stick = Stick::Heading;
        for i in 0..6 {
            rows.extend(lines(&format!("a{i}"), &[&format!("a{i}")]));
        }
        Stack {
            head: lines("", &["prompt", "choice"]),
            parts: vec![(Which::Sessions, rows)],
            open: true,
            ..Stack::default()
        }
    }

    fn mark(stack: &mut Stack, key: &str) {
        let line = stack.parts[0].1.iter_mut().find(|l| l.key == key);
        line.unwrap().marked = true;
    }

    // [usage.login] Phone rows have a blank tap target between logins.
    #[test]
    fn a_separator_within_the_table_keeps_the_session_heading() {
        let mut rows = lines(
            "",
            &[
                "Sessions", "one 1", "", "two 2", "", "Next", "a", "b", "c", "d", "e",
            ],
        );
        rows[0].stick = Stick::Heading;
        rows[5].stick = Stick::Heading;
        let stack = Stack {
            parts: vec![(Which::Usage, rows)],
            open: true,
            ..Stack::default()
        };
        let at = |offset| shown(&stack.clone().place(40, 8, &mut freely(offset)));
        assert_eq!(at(2)[2..4], ["Sessions", "two 2"]);
        assert_eq!(at(4)[2..4], ["", "Next"]);
    }

    #[test]
    fn a_list_scrolls_under_its_count_and_the_name_of_the_group() {
        let mut scroll = Scroll::default();
        let mut at = |key: &str| {
            let mut stack = sessions();
            mark(&mut stack, key);
            shown(&stack.place(80, 12, &mut scroll)).split_off(4)
        };
        assert_eq!(
            at("v0"),
            [
                "count", "search", "", "Vapor", "v0", "summary", "v1", "summary"
            ]
        );
        // The whole item is in view, and the group's name takes a row of the one above.
        assert_eq!(
            at("v3"),
            [
                "count", "search", "Vapor", "v2", "summary", "v3", "summary", "v4"
            ]
        );
        assert_eq!(
            at("a5"),
            ["count", "search", "api", "a1", "a2", "a3", "a4", "a5"]
        );
        // Up again: it scrolls only as far as it must.
        assert_eq!(
            at("a2"),
            ["count", "search", "api", "a1", "a2", "a3", "a4", "a5"]
        );
        assert_eq!(
            at("a0"),
            ["count", "search", "api", "a0", "a1", "a2", "a3", "a4"]
        );
    }

    #[test]
    fn the_wheel_moves_the_rows_and_the_next_key_brings_the_highlight_back() {
        let mut stack = sessions();
        mark(&mut stack, "v0");
        let mut scroll = freely(9);
        let rows = shown(&stack.place(80, 12, &mut scroll));
        assert_eq!(rows[4..8], ["count", "search", "Vapor", "v4"]);
        scroll.free = false;
        let mut stack = sessions();
        mark(&mut stack, "v0");
        let rows = shown(&stack.place(80, 12, &mut scroll));
        assert_eq!(rows[4..8], ["count", "search", "Vapor", "v0"]);
    }

    #[test]
    fn a_row_knows_what_the_edges_hide_of_its_item() {
        let cuts = |offset| {
            let frame = sessions().place(80, 12, &mut freely(offset));
            let cut = frame.rows.into_iter().filter(|r| r.cut != Cut::default());
            cut.map(|r| (r.key, r.cut.above, r.cut.below))
                .collect::<Vec<_>>()
        };
        // The name of the group stands where the title would be.
        assert_eq!(cuts(10), [("v4".into(), Some(9), None)]);
        assert_eq!(cuts(9), []);
        assert_eq!(cuts(7), [("v5".into(), None, Some(8))]);
    }

    #[test]
    fn a_line_at_the_edge_shows_which_part_of_the_list_is_in_view() {
        let thumbs = |rows, offset| sessions().place(80, rows, &mut freely(offset)).thumbs;
        assert_eq!(thumbs(40, 0), [], "all of it is in view");
        // Six rows stay at the top. Of the other 22, there is room for 14.
        assert_eq!(thumbs(20, 0), [(79, 6..14)]);
        assert_eq!(thumbs(20, 4), [(79, 9..17)]);
        assert_eq!(thumbs(20, 8), [(79, 12..20)]);
    }

    #[test]
    fn a_column_beside_the_list_has_cells_and_a_scroll_place_of_its_own() {
        let mut stack = sessions();
        mark(&mut stack, "v0");
        let alone = stack.place_in(Margins::of(70), 12, &mut Scroll::default());
        let with = |scroll: &mut Scroll| {
            let logs = (0..20).map(|i| format!("log {i}"));
            let line = |words| Line::new("v0", vec![Piece::new(Tone::On, words)]);
            let mut side: Vec<_> = logs.map(line).collect();
            side[4].marked = true;
            let mut frame = alone.clone();
            frame.beside(
                Margins::around(70, 45),
                1..11,
                Which::Sessions,
                side,
                scroll,
            );
            frame
        };
        let mut scroll = Scroll::default();
        let words = |frame: &Frame, col| shown(frame)[frame.at(col, 8).unwrap()].clone();
        assert_eq!(words(&with(&mut scroll), 70), "log 7", "from the top");
        scroll.offset = 3;
        let frame = with(&mut scroll);
        assert_eq!(words(&frame, 70), "log 10");
        assert_eq!(scroll.offset, 3);
        // What was there stays as it was, and so does the row that Enter is about.
        assert_eq!(words(&frame, 69), "v0");
        assert_eq!(frame.rows[..alone.rows.len()], alone.rows);
        assert!(alone.target().is_some());
        assert_eq!(frame.target(), alone.target());
        assert_eq!(frame.at(70, 0), None, "the first row is blank");
        assert_eq!(frame.at(70, 11), None, "and so is the last one");
        // Each has its line: 6 rows of 22 from the start, and 10 of 20 from the fourth on.
        assert_eq!(frame.thumbs, [(69, 6..7), (118, 2..7)]);
    }

    // [screen.rows]
    #[test]
    fn the_last_parts_stand_at_the_bottom_while_there_is_room() {
        let rows = |rows| {
            let stack = Stack {
                tall: true,
                low: 3,
                ..busy()
            };
            shown(&stack.place(80, rows, &mut Scroll::default()))
        };
        let tall = rows(24);
        assert_eq!(tall[5..10], ["title", "request", "answers", "", "more"]);
        assert_eq!(tall[10..17].concat(), "");
        let last = ["", "missions", "", "outlook", "", "one", "two"];
        assert_eq!((tall.len(), &tall[17..]), (24, &last.map(String::from)[..]));
        assert_eq!(rows(19)[9..14], ["more", "", "", "", "missions"]);
    }

    // [screen.rows]
    #[test]
    fn what_was_tapped_stays_and_pushes_the_rows_after_it_down() {
        // Three logins stand at the end, and one of them has two rows more while it is open.
        let place = |open: &str, rows, scroll: &mut Scroll| {
            let login = |key: &str| {
                let more = if key == open { 3 } else { 1 };
                let mut login = lines(key, &[key, "one", "two"][..more]);
                login[0].marked = key == open;
                login
            };
            let mut stack = Stack { low: 1, ..busy() };
            stack.parts[3].1 = ["a", "b", "c"].into_iter().flat_map(login).collect();
            shown(&stack.place(80, rows, scroll))
        };
        let tapped = |key: &str, y| Scroll {
            tapped: Some((Which::Usage, key.into(), y)),
            ..freely(0)
        };
        assert_eq!(
            place("", 22, &mut Scroll::default())[18..],
            ["", "a", "b", "c"]
        );
        let mut scroll = tapped("a", 19);
        assert_eq!(place("a", 22, &mut scroll)[18..], ["", "a", "one", "two"]);
        // The end of the last one has to be in view, so that one moves as far as it must.
        let rows = place("c", 22, &mut tapped("c", 21));
        assert_eq!(rows[16..], ["", "a", "b", "c", "one", "two"]);
        // It closes again, and the next key brings everything back to the bottom.
        assert_eq!(place("", 22, &mut scroll)[18..], ["", "a", "b", "c"]);
        assert!(scroll.follow());
        assert_eq!(
            place("a", 22, &mut scroll)[16..],
            ["", "a", "one", "two", "b", "c"]
        );

        // Without rows to spare, the list scrolls instead.
        let mut scroll = tapped("c", 9);
        scroll.offset = 1;
        assert_eq!(place("c", 9, &mut scroll)[6..], ["c", "one", "two"]);
        assert_eq!(scroll.offset, 3);
        let mut scroll = tapped("b", 8);
        assert_eq!(place("b", 10, &mut scroll)[6..], ["a", "b", "one", "two"]);
        assert_eq!(scroll.offset, 1, "no further");
    }

    /// The rows with their places, of a wall with the tiles `a` and `b` beside each other and
    /// `c` under them. There is room for 6 of their 8 rows.
    fn tiles(at: Option<&str>, scroll: &mut Scroll) -> Frame {
        tiles_with(at, scroll, |key, rows| {
            let row = |n| Line {
                tap: (n == 0).then(|| Tap(format!("open {key}"))),
                ..Line::new("", vec![words(&format!("{key}{n}"))])
            };
            (0..rows).map(row).collect()
        })
    }

    fn tiles_with(
        at: Option<&str>,
        scroll: &mut Scroll,
        tile: impl Fn(&str, u16) -> Vec<Line>,
    ) -> Frame {
        let group = Group {
            name: Some(Line::new("name", vec![words("Group")])),
            items: ["a", "b", "c"].map(String::from).into(),
            ..Group::default()
        };
        let wall = Wall::new(vec![group], 2, 6, Height::Three);
        let first = Margins::around(60, 10);
        let mut frame = Frame::empty(90);
        let above = [(first.over(2), "count"), (first, "find")];
        let above = above.map(|(margins, words)| (margins, lines("", &[words]).remove(0)));
        frame.tiles(
            (Which::Sessions, first, 0, 2..8),
            (above.into(), &wall),
            at,
            scroll,
            tile,
        );
        frame
    }

    // [screen.select]
    #[test]
    fn a_tile_that_is_cut_at_an_edge_keeps_the_rest_of_its_title() {
        let title = "one two three four";
        let mut hidden = [0, 0];
        for offset in 0..6 {
            let mut scroll = Scroll {
                offset,
                ..Scroll::default()
            };
            let frame = tiles_with(None, &mut scroll, |_, _| {
                Line::flow("", Tone::Text, title, 7)
            });
            let mut rows: HashMap<&str, Vec<usize>> = HashMap::new();
            for row in &frame.rows {
                let Some(nth) = row.nth else { continue };
                let all = rows.entry(&row.key).or_default();
                all.push(nth);
                for more in row.beyond.iter().filter_map(|row| row.nth) {
                    hidden[usize::from(more > nth)] += 1;
                    all.push(more);
                }
            }
            for (key, mut all) in rows {
                all.sort_unstable();
                assert_eq!(all, [0, 1, 2], "{key}, {offset} rows down");
            }
        }
        assert!(hidden[0] > 0 && hidden[1] > 0, "{hidden:?}");
    }

    // [screen.rows]
    #[test]
    fn tiles_stand_beside_each_other_and_scroll_under_the_count() {
        let mut scroll = Scroll::default();
        let places = |frame: &Frame| -> Vec<(u16, u16, String)> {
            let rows = frame.rows.iter().zip(shown(frame));
            rows.map(|(row, words)| (row.margins.from, row.y, words))
                .collect()
        };
        let at = |places: &[(u16, u16, &str)]| -> Vec<(u16, u16, String)> {
            let places = places.iter();
            places
                .map(|(x, y, words)| (*x, *y, (*words).to_owned()))
                .collect()
        };
        let frame = tiles(Some("b"), &mut scroll);
        let first = [
            (60, 0, "count"),
            (60, 1, "find"),
            (60, 2, "Group"),
            (60, 3, "a0"),
            (60, 4, "a1"),
            (60, 5, "a2"),
            (74, 3, "b0"),
            (74, 4, "b1"),
            (74, 5, "b2"),
            (60, 7, "c0"),
        ];
        assert_eq!(places(&frame), at(&first));
        assert_eq!(frame.thumbs, [(89, 2..6)]);
        // The heading runs across both columns.
        let across = |row: usize| frame.rows[row].margins.across();
        assert_eq!((across(0), across(1)), (60..88, 60..74));
        // One row has the mark, and all of them are the same thing to tap.
        let of = |key: &'static str| frame.rows.iter().filter(move |row| row.key == key);
        assert_eq!(
            of("b").map(|row| row.marked).collect::<Vec<_>>(),
            [true, false, false]
        );
        assert!(of("b").all(|row| row.tap == Some(Tap("open b".into()))));
        assert!(of("a").all(|row| !row.marked && row.cut == Cut::default()));
        assert!(of("c").all(|row| row.cut.below == Some(2)));
        assert!(frame.rows.iter().all(|row| row.region == Region::Tiles));

        // It scrolls as far as it must, and says where the whole of a tile is in view.
        let frame = tiles(Some("c"), &mut scroll);
        let last = [(60, 5, "c0"), (60, 6, "c1"), (60, 7, "c2")];
        assert_eq!(places(&frame)[6..], at(&last));
        assert_eq!(places(&frame)[2], (60, 2, "a1".into()));
        assert_eq!((scroll.offset, frame.rows[2].cut.above), (2, Some(0)));
        assert_eq!(frame.thumbs, [(89, 4..8)]);
        tiles(Some("a"), &mut scroll);
        assert_eq!(scroll.offset, 0);
        // The wheel can go anywhere but beyond the end.
        scroll = freely(40);
        tiles(Some("a"), &mut scroll);
        assert_eq!(scroll.offset, 2);
    }

    #[test]
    fn a_tall_board_scrolls_to_the_highlighted_model() {
        let mut board = lines(
            "",
            &["Claude", "", "Codex", "", "Neon", "", "Kimi", "", "Mission"],
        );
        board[8].left = vec![Piece::new(Tone::On, " Mission ")];
        let stack = Stack {
            head: lines("", &["prompt", "choice"]),
            board,
            ..busy()
        };
        let rows = shown(&stack.place(40, 9, &mut Scroll::default()));
        assert_eq!(rows[..3], ["", "prompt", "choice"]);
        assert_eq!(rows[8], " Mission ");
    }

    fn any_line() -> impl Strategy<Value = Line> {
        let piece = prop_oneof![
            (r"[ a-z鍵é👩‍🚀\x1b]{0,30}", any::<bool>()).prop_map(|(text, on)| {
                let tone = if on { Tone::On } else { Tone::Text };
                Piece::tap(tone, text, "t")
            }),
            (0_u16..30).prop_map(|cells| Piece::Bar {
                left: 40,
                cells,
                tone: Tone::Text
            }),
            Just(Piece::Mark(Mark::Client(Client::Codex))),
            Just(Piece::Mark(Mark::Vapor)),
            any::<bool>().prop_map(|on| Piece::switch(on, Tone::Good)),
            Just(Piece::Keycap("⌘,".into())),
        ];
        let side = proptest::collection::vec(piece, 0..4);
        let stick = prop_oneof![Just(Stick::No), Just(Stick::Top), Just(Stick::Heading)];
        (
            side.clone(),
            side,
            0_u16..90,
            any::<bool>(),
            proptest::option::of(0_u16..90),
            stick,
            "[ab]{0,1}",
        )
            .prop_map(|(left, right, indent, marked, cursor, stick, key)| Line {
                left,
                right,
                indent,
                marked,
                cursor,
                stick,
                key,
                ..Line::default()
            })
    }

    proptest! {
        #[test]
        fn nothing_leaves_the_pane_or_overlaps(
            head in proptest::collection::vec(any_line(), 0..4),
            board in proptest::collection::vec(any_line(), 0..6),
            part in proptest::collection::vec(any_line(), 0..20),
            (cols, rows) in (0_u16..130, 0_u16..30),
            offset in 0_usize..40,
            (open, free, tall) in any::<(bool, bool, bool)>(),
            low in 0_usize..3,
            tapped in proptest::option::of(("[ab]", 0_usize..30)),
        ) {
            let parts = vec![(Which::Queue, part.clone()), (Which::Usage, part)];
            let stack = Stack { head, board, parts, open, tall, low, space: None };
            let tapped = tapped.map(|(key, y)| (Which::Usage, key, y));
            let mut scroll = Scroll { offset, free, tapped };
            let frame = stack.clone().place(cols, rows, &mut scroll);
            let hidden = frame.rows.iter().filter(|_| scroll.tapped.is_none());
            let ways = hidden.flat_map(|r| {
                let ways = [r.cut.above, r.cut.below].into_iter().flatten();
                ways.map(move |offset| (r, offset))
            });
            for (row, offset) in ways {
                // There, all of the item is in view.
                let there = stack.clone().place(cols, rows, &mut freely(offset));
                let whole = |r: &Row| r.item() == row.item() && r.cut == Cut::default();
                prop_assert!(there.rows.iter().any(whole), "{row:?} {:?}", there.rows);
            }
            prop_assert!(frame.rows.len() <= usize::from(rows));
            prop_assert!(frame.rows.iter().zip(0..).all(|(row, y)| row.y == y));
            prop_assert!(frame.thumbs.iter().all(|(_, on)| on.end <= rows));
            let cut = frame.rows.iter().any(|r| r.cut != Cut::default());
            prop_assert!(!(cut && frame.thumbs.is_empty()), "{frame:?}");
            for row in &frame.rows {
                let mut free = 0;
                for spot in &row.spots {
                    prop_assert!(spot.x >= free, "{row:?}");
                    free = spot.x + spot.width;
                }
                prop_assert!(free <= cols.max(3), "{free} on {cols}: {row:?}");
                prop_assert!(row.cursor.is_none_or(|c| c < cols.max(1)));
            }
        }
    }
}
