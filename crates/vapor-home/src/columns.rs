// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Sessions and missions share the right column until someone opens a detail. Where a third
//! column fits, the grid and the preview can both stay in view.

use crate::layout::{Margins, Region};
use crate::view::{Code, Group, Line};
use std::cmp::Reverse;

/// From this width on, sessions leave the stack under the prompt.
const TWO: u16 = 92;
/// From this width on, the preview fits beside the grid.
const MANY: u16 = 219;
/// A compact tile leaves room for a title and a project at this width.
const COMPACT: u16 = 34;
/// From this height on, the tiles of such a pane show what the sessions did last.
pub const HIGH: u16 = 60;

/// Cells for the words of the first steps, at most.
const FIRST: u16 = 61;
/// Cells for the words of one tile, at least and at most.
const TILE: (u16, u16) = (47, 60);
/// Cells for the words of the small screen beside other columns, as many as in a pane of 54. It
/// has fewer where the preview needs them, and more where nothing else does.
const MAIN: u16 = 50;
/// Empty cells between two columns, about as wide as an empty row is high.
const APART: u16 = 2;
/// Cells around the words of a column.
const AROUND: u16 = 4;
/// Cells for the words of the preview: at least beside the small screen, at least beside tiles,
/// and at most, because longer rows are hard to read.
const PREVIEW: (u16, u16, u16) = (40, 50, 81);

/// Rows of a tile that shows what its session did last, at least and at most. With 15 it says
/// everything that it has.
const TALL: (usize, usize) = (7, 15);
/// A list shows this many of its items, or only its name.
const FEW: usize = 4;

/// The columns of a pane, from left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Columns {
    /// The prompt and the lists: the small screen.
    pub main: Margins,
    /// More about one item.
    pub side: Option<Margins>,
    /// The first column of tiles, and how many there are.
    pub tiles: Option<(Margins, u16)>,
}

impl Columns {
    /// The reader uses the detail column where it fits.
    pub(crate) fn conversation(&self) -> Margins {
        self.side.unwrap_or(self.main)
    }

    /// Only the small screen.
    pub fn one(cols: u16) -> Self {
        Self {
            main: Margins::of(cols),
            side: None,
            tiles: None,
        }
    }

    /// The first steps. Their rows are short, so a button at the right end stays near them.
    pub fn first(cols: u16) -> Self {
        let mut columns = Self::one(cols);
        let width = &mut columns.main.width;
        *width = FIRST.min(*width);
        columns
    }

    /// [screen.widths] Keep the left edge of the grid and the reader in the same
    /// place. A two-column pane gives their shared space to one at a time.
    pub(crate) fn home(cols: u16, detail: bool) -> Self {
        let mut layout = Self::of(cols);
        if !detail
            && layout.tiles.is_none()
            && let Some(side) = layout.side.take()
        {
            let room = cols - side.from;
            let across = (room / (COMPACT + AROUND)).clamp(1, 2);
            let first = Margins::around(side.from, room / across - AROUND);
            layout.tiles = Some((first, across));
        }
        layout
    }

    /// In a single column, two compact tiles can share the space under the prompt.
    pub(crate) fn inline(&self) -> (Margins, u16) {
        let cols = self.main.cols;
        if cols >= 2 * (COMPACT + AROUND) {
            (Margins::around(0, cols / 2 - AROUND), 2)
        } else {
            (self.main, 1)
        }
    }

    pub fn of(cols: u16) -> Self {
        if cols < TWO {
            return Self::one(cols);
        }
        // What is left for words.
        let rest = cols - AROUND - APART - AROUND;
        if cols < MANY {
            // Leave room for two tiles before giving extra cells to the prompt.
            let grid = 2 * TILE.0 + AROUND;
            let main = MAIN.clamp(rest.saturating_sub(grid), rest - PREVIEW.0);
            let main = Margins::around(0, main.min(Margins::of(cols).width));
            let side = (rest - main.width).min(PREVIEW.2);
            return Self {
                main,
                side: Some(Margins::around(main.end() + APART, side)),
                tiles: None,
            };
        }
        let main = Margins::around(0, MAIN);
        let rest = rest - MAIN - APART - AROUND;
        let across = (rest + AROUND - PREVIEW.1) / (TILE.0 + AROUND);
        let gaps = AROUND * (across - 1);
        // The preview gets most of what the tiles don't need, because it is for reading.
        let side = PREVIEW.1 + (rest - TILE.0 * across - gaps - PREVIEW.1) * 4 / 5;
        let side = Margins::around(main.end() + APART, side.min(PREVIEW.2));
        let tile = ((rest - side.width - gaps) / across).min(TILE.1);
        let first = Margins::around(side.end() + APART, tile);
        Self {
            main,
            side: Some(side),
            tiles: Some((first, across)),
        }
    }

    /// Where the words of the last row stand: under the lists, and under the preview on a day
    /// that fills it, because it is about the same item.
    pub fn foot(&self, preview: bool) -> Margins {
        let main = self.main;
        let side = self
            .side
            .or_else(|| self.tiles.map(|(first, n)| first.over(n)))
            .filter(|_| preview);
        side.map_or(main, |side| Margins {
            cols: side.end(),
            width: side.left + side.width - main.left,
            ..main
        })
    }

    /// The column that this cell belongs to.
    pub const fn region(&self, col: u16) -> Region {
        match (self.side, self.tiles) {
            (_, Some((first, _))) if col >= first.from => Region::Tiles,
            (Some(side), _) if col >= side.from => Region::Side,
            _ => Region::Main,
        }
    }

    /// Whether tiles have room for what their sessions did last.
    pub const fn high(cols: u16, rows: u16) -> bool {
        cols >= TWO && rows >= HIGH
    }
}

/// Where an item stands among all of them, before anything scrolls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub key: String,
    /// Tiles that stand beside each other share it.
    shelf: usize,
    pub column: u16,
    pub top: usize,
    pub rows: usize,
    /// Keep asking for activity even while the card uses only its heading.
    tall: bool,
    /// The name of a group whose items have no room.
    pub name: Option<Line>,
}

impl Place {
    /// It has room for what its session did last.
    pub const fn is_tall(&self) -> bool {
        self.tall
    }
}

/// All tiles, as they would stand in a pane that is high enough.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wall {
    pub places: Vec<Place>,
    /// The name of each group, with its column and its row.
    pub names: Vec<(u16, usize, Line)>,
    pub rows: usize,
}

/// Tiles beside each other, some of them with the name of their group above.
type Shelf = Vec<(Option<Line>, String)>;

/// A highlight follows its session. An unselected grid keeps the same
/// place in the list, even if a card has disappeared since the last frame.
pub(crate) enum Anchor<'a> {
    Selected(&'a str),
    Position(usize),
}

fn is_named(shelf: &[(Option<Line>, String)]) -> bool {
    shelf.iter().any(|(name, _)| name.is_some())
}

/// Puts the tiles of the groups on shelves. A group stands beside the one before it only when
/// all of it fits there, so that nobody has to look for the rest of it.
fn pack(groups: Vec<Group>, across: usize) -> Vec<Shelf> {
    let mut shelves: Vec<Shelf> = Vec::new();
    for mut group in groups {
        let fits = |shelf: &&mut Shelf| shelf.len() + group.items.len() <= across;
        let tiles = |items: Vec<String>, name: &mut Option<Line>| -> Shelf {
            items.into_iter().map(|key| (name.take(), key)).collect()
        };
        if let Some(shelf) = shelves.last_mut().filter(fits) {
            shelf.extend(tiles(group.items, &mut group.name));
            continue;
        }
        let mut items = group.items.into_iter();
        loop {
            let some: Vec<_> = items.by_ref().take(across).collect();
            if some.is_empty() {
                break;
            }
            shelves.push(tiles(some, &mut group.name));
        }
    }
    shelves
}

/// How high tiles may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Height {
    /// As high as there is room for.
    Tall,
    /// Up to two lines each for the title and summary.
    Low,
    /// A title and one row of the latest activity.
    Two,
    /// Three rows, whether they all fit or not.
    Three,
}

impl Height {
    /// Prefer wrapping over clipping. On a long scrolling list the few
    /// visible shelves keep a row for the latest update.
    fn rows(self, shelves: &[Shelf], room: usize, across: usize) -> usize {
        let names = shelves.iter().filter(|shelf| is_named(shelf)).count();
        let available = room.saturating_sub(names);
        let count = shelves.len().max(1);
        let each = available / count;
        match self {
            Self::Tall if each >= TALL.0 => each.min(TALL.1),
            Self::Two => 2,
            Self::Three => 3,
            _ => {
                // In one column, use the full four rows when two complete
                // cards still fit. A very long list keeps its denser layout.
                let single = across == 1 && available >= 8 && count.div_ceil(2) <= available;
                if single || available >= 4 && available >= 2 * count {
                    4
                } else if available >= 3 {
                    3
                } else {
                    2
                }
            }
        }
    }
}

impl Wall {
    /// Places the items of these groups in `room` rows, or in more when they need them.
    pub fn new(groups: Vec<Group>, across: u16, room: usize, height: Height) -> Self {
        Self::measured(groups, across, room, height, None, |_, rows| rows)
    }

    /// Align the cards on each shelf without reserving unused lines.
    /// Never measure a long scrolling list just to draw its visible cards.
    pub(crate) fn measured(
        groups: Vec<Group>,
        across: u16,
        room: usize,
        height: Height,
        anchor: Option<Anchor<'_>>,
        mut used: impl FnMut(&str, usize) -> usize,
    ) -> Self {
        let across = usize::from(across.max(1));
        let groups = groups.into_iter().filter(|group| !group.items.is_empty());
        let (last, groups): (Vec<_>, Vec<_>) = groups.partition(|group| group.last);
        // At the bottom, the groups that can wait need a row for their names.
        let names = last.len().div_ceil(across);
        let shelves = pack(groups, across);
        let available = room.saturating_sub(names);
        let height_limit = height.rows(&shelves, available, across);
        // [screen.rows] Every shelf has at least two lines. At most half
        // a viewport of shelves can fit on either side of the selected
        // card, or below the first one after a wheel scroll. Reserve the
        // maximum elsewhere, without rendering a long list off screen.
        let radius = room.div_ceil(2);
        let measure = height_limit > 2;
        let center = if shelves.len() <= room {
            shelves.len() / 2
        } else {
            anchor.map_or(0, |anchor| {
                let mut end = 0;
                shelves
                    .iter()
                    .position(|s| match anchor {
                        Anchor::Selected(key) => s.iter().any(|(_, id)| id == key),
                        Anchor::Position(index) => {
                            end += s.len();
                            index < end
                        }
                    })
                    .unwrap_or(shelves.len())
                    // [screen.rows] A wheel event can overshoot the end.
                    // Measure the same last viewport before and after
                    // the offset is clamped to the bottom of the list.
                    .min(shelves.len().saturating_sub(radius))
            })
        };
        let mut wall = Self::default();
        for (i, shelf) in shelves.into_iter().enumerate() {
            let rows = if measure && i.abs_diff(center) <= radius {
                shelf
                    .iter()
                    .map(|(_, key)| used(key, height_limit))
                    .max()
                    .unwrap_or(height_limit)
                    .clamp(2, height_limit)
            } else {
                height_limit
            };
            wall.add(shelf, rows);
        }
        let (count, mut waits) = (last.len(), Vec::new());
        for (n, group) in last.into_iter().enumerate() {
            let alone = waits.is_empty() && n + 1 == count;
            let room = room.saturating_sub(if alone { 0 } else { names });
            if count == 1
                && group.list
                && group.name.is_some()
                && wall.under(&group, 2, across, room)
            {
                continue;
            }
            // A small group outside Rex can fit at its measured height.
            // Never format an unbounded folded group to decide if it fits.
            let height = if measure && !group.list && group.items.len() <= across {
                group
                    .items
                    .iter()
                    .map(|key| used(key, height_limit))
                    .max()
                    .unwrap_or(height_limit)
                    .clamp(2, height_limit)
            } else {
                height_limit
            };
            waits.extend(wall.squeeze(group, height, across, room));
        }
        if height_limit >= TALL.0 {
            for place in &mut wall.places {
                place.tall = place.rows > 1;
            }
        }
        wall.fold(waits, across);
        wall
    }

    fn next_shelf(&self) -> usize {
        self.places.last().map_or(0, |last| last.shelf + 1)
    }

    fn add(&mut self, tiles: Shelf, rows: usize) {
        let row = self.rows;
        let shelf = self.next_shelf();
        let top = row + usize::from(is_named(&tiles));
        for (column, (name, key)) in (0..).zip(tiles) {
            self.names.extend(name.map(|name| (column, row, name)));
            self.put(key, shelf, column, top, rows);
        }
    }

    fn put(&mut self, key: String, shelf: usize, column: u16, top: usize, rows: usize) {
        self.rows = self.rows.max(top + rows);
        self.places.push(Place {
            key,
            shelf,
            column,
            top,
            rows,
            tall: false,
            name: None,
        });
    }

    /// Adds all tiles of a group under the others, if they fit into `room` rows.
    fn under(&mut self, group: &Group, height: usize, across: usize, room: usize) -> bool {
        let rows = group.items.len().div_ceil(across) * height;
        let fits = self.rows + usize::from(group.name.is_some()) + rows <= room;
        for shelf in pack(vec![group.clone()], across)
            .into_iter()
            .filter(|_| fits)
        {
            self.add(shelf, height);
        }
        fits
    }

    /// Adds a group that can wait, when it fits into `room` rows and nothing has to move for
    /// it. Otherwise it comes back. A list shows as many of its items as there are rows left.
    fn squeeze(
        &mut self,
        group: Group,
        height: usize,
        across: usize,
        room: usize,
    ) -> Option<Group> {
        let few = group.items.len().min(FEW);
        if let Some((shelf, column, top)) = self.beside(&group, height, across)
            && (!group.list || top + few <= room)
        {
            self.names
                .extend(group.name.map(|name| (column, top - 1, name)));
            for (n, key) in group.items.into_iter().enumerate() {
                match n {
                    _ if !group.list => self.put(key, shelf, column + n as u16, top, height),
                    _ if top + n < room => self.put(key, shelf, column, top + n, 1),
                    _ => {}
                }
            }
            return None;
        }
        let shelf = self.next_shelf();
        let top = self.rows + usize::from(group.name.is_some());
        if group.list && top + few <= room {
            self.names
                .extend(group.name.map(|name| (0, self.rows, name)));
            for (y, key) in (top..room).zip(group.items) {
                self.put(key, shelf, 0, y, 1);
            }
            return None;
        }
        let fits = !group.list && self.under(&group, height, across, room);
        (!fits).then_some(group)
    }

    /// The shelf, the column, and the row at which all of this group stands beside the last
    /// tiles, if there is room.
    fn beside(&self, group: &Group, height: usize, across: usize) -> Option<(usize, u16, usize)> {
        let last = self.places.last()?;
        // Only a shelf that has names has a row for another one.
        let (_, row, _) = self.names.last()?;
        let columns = if group.list { 1 } else { group.items.len() };
        let fits = (group.list || last.rows == height)
            && last.top == row + 1
            && usize::from(last.column) + 1 + columns <= across;
        fits.then_some((last.shelf, last.column + 1, last.top))
    }

    /// Puts the names of the groups that had no room at the bottom.
    fn fold(&mut self, groups: Vec<Group>, across: usize) {
        let top = self.rows;
        let shelf = self.next_shelf();
        for (n, group) in groups.into_iter().enumerate() {
            let (down, column) = (n / across, (n % across) as u16);
            let key = match &group.name {
                Some(name) => name.key.clone(),
                None => group.items[0].clone(),
            };
            self.put(key, shelf + down, column, top + down, 1);
            if let Some(place) = self.places.last_mut() {
                place.name = group.name;
            }
        }
    }

    pub fn find(&self, key: &str) -> Option<&Place> {
        self.places.iter().find(|place| place.key == key)
    }

    /// The item that stands where another one was.
    pub fn near(&self, column: u16, top: usize) -> Option<&Place> {
        let far = |p: &&Place| (p.top.abs_diff(top), p.column.abs_diff(column));
        self.places.iter().min_by_key(far)
    }

    /// The item that a key leads to, or nothing when there is none on that side. `page` is how
    /// many rows are in view.
    pub fn step(&self, from: Option<&str>, code: Code, page: usize) -> Option<&Place> {
        let Some(here) = from.and_then(|key| self.find(key)) else {
            return self.places.first();
        };
        match code {
            Code::Home => self.places.first(),
            Code::End => self.places.last(),
            Code::Left | Code::Right => self.aside(here, code == Code::Left),
            Code::Up | Code::Down => self.over(here, code == Code::Up),
            Code::PageUp | Code::PageDown => {
                let up = code == Code::PageUp;
                let mut to = self.over(here, up)?;
                while let Some(next) = self.over(to, up)
                    && next.top.abs_diff(here.top) < page
                {
                    to = next;
                }
                Some(to)
            }
            _ => None,
        }
    }

    fn aside(&self, here: &Place, left: bool) -> Option<&Place> {
        let shelf = self.places.iter().filter(|p| p.shelf == here.shelf);
        shelf
            .filter(|p| match left {
                true => p.column < here.column,
                false => p.column > here.column,
            })
            .min_by_key(|p| (p.column.abs_diff(here.column), p.top.abs_diff(here.top)))
    }

    /// The item above or below: in the same list, or else on the next shelf, as near to this
    /// column as there is one.
    fn over(&self, here: &Place, up: bool) -> Option<&Place> {
        let same = |p: &&Place| p.shelf == here.shelf && p.column == here.column;
        let mut list = self.places.iter().filter(same);
        let next = if up {
            list.rfind(|p| p.top < here.top)
        } else {
            list.find(|p| p.top > here.top)
        };
        next.or_else(|| {
            let shelf = if up {
                here.shelf.checked_sub(1)?
            } else {
                here.shelf + 1
            };
            let tiles = self.places.iter().filter(|p| p.shelf == shelf);
            let far = |p: &&Place| p.column.abs_diff(here.column);
            if up {
                tiles.min_by_key(|p| (far(p), Reverse(p.top)))
            } else {
                tiles.min_by_key(|p| (far(p), p.top))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{Piece, Tone};
    use proptest::prelude::*;

    /// The first cell of each column, and its width: the small screen, the preview, and tiles.
    fn cells(cols: u16) -> Vec<(u16, u16)> {
        positions(Columns::of(cols))
    }

    fn positions(columns: Columns) -> Vec<(u16, u16)> {
        let tiles = columns
            .tiles
            .into_iter()
            .flat_map(|(first, across)| (0..across).map(move |n| first.column(n)));
        let all = std::iter::once(columns.main)
            .chain(columns.side)
            .chain(tiles);
        all.map(|m| (m.left, m.width)).collect()
    }

    // [screen.widths]
    #[test]
    fn a_wider_pane_adds_columns_at_the_right() {
        assert_eq!(cells(91), [(3, 87)]);
        assert_eq!(cells(92), [(3, 42), (51, 40)]);
        assert_eq!(cells(104), [(3, 50), (59, 44)]);
        assert_eq!(cells(141), [(3, 50), (59, 81)]);
        // The reader stops at 81 cells. The grid uses the rest.
        assert_eq!(cells(156), [(3, 50), (59, 81)]);
        assert_eq!(cells(218), [(3, 100), (109, 81)]);
        assert_eq!(cells(219), [(3, 50), (59, 54), (119, 47), (170, 47)]);
        let tiles = [(146, 53), (203, 53), (260, 53)];
        assert_eq!(cells(315), [&[(3, 50), (59, 81)][..], &tiles].concat());
        let tiles = [(146, 50), (200, 50), (254, 50), (308, 50)];
        assert_eq!(cells(360), [&[(3, 50), (59, 81)][..], &tiles].concat());
        // The first one is the pane that the drawings show.
        assert_eq!(Columns::of(104).main, Margins::of(54));
    }

    fn name(key: &str) -> Option<Line> {
        Some(Line::new(key, vec![Piece::new(Tone::Text, key)]))
    }

    fn group(key: &str, count: usize) -> Group {
        Group {
            name: name(key),
            items: (1..=count).map(|n| format!("{key}{n}")).collect(),
            ..Group::default()
        }
    }

    /// The groups of the drawing, with a session outside Rex and some that are closed.
    fn busy() -> Vec<Group> {
        let outside = Group {
            last: true,
            ..group("outside", 1)
        };
        let closed = Group {
            last: true,
            list: true,
            ..group("closed", 14)
        };
        vec![group("a", 7), group("b", 4), group("c", 1), outside, closed]
    }

    /// Column, row, and height of each item.
    fn places(wall: &Wall) -> Vec<(&str, u16, usize, usize)> {
        let places = wall.places.iter();
        places
            .map(|p| (p.key.as_str(), p.column, p.top, p.rows))
            .collect()
    }

    fn names(wall: &Wall) -> Vec<(&str, u16, usize)> {
        let names = wall.names.iter();
        names
            .map(|(column, row, line)| (line.key.as_str(), *column, *row))
            .collect()
    }

    // [screen.rows]
    #[test]
    fn the_last_row_ends_where_the_preview_does() {
        let words = |cols, preview| {
            let foot = Columns::of(cols).foot(preview);
            foot.left..foot.left + foot.width
        };
        let all = [54, 104, 219].map(|cols| words(cols, true));
        assert_eq!(all, [3..53, 3..103, 3..113]);
        assert_eq!(words(219, false), 3..53, "nothing stands beside the lists");
    }

    // [screen.widths] [screen.tap]
    #[test]
    fn compact_shelves_use_spare_rows_for_wrapping_before_clipping() {
        for (available, rows) in [(2, 2), (6, 3), (8, 4), (20, 4)] {
            let group = Group {
                items: (0..8).map(|i| format!("card-{i}")).collect(),
                ..Group::default()
            };
            let wall = Wall::new(vec![group], 2, available, Height::Low);
            assert_eq!(wall.rows, rows * 4);
            assert!(wall.places.iter().all(|place| place.rows == rows));
            let next = wall.step(Some("card-1"), Code::Down, available).unwrap();
            assert_eq!(next.key, "card-3");
        }
    }

    // [screen.widths] [screen.tap]
    #[test]
    fn short_cards_share_a_shelf_without_reserving_unused_continuations() {
        let group = Group {
            items: ["a", "b", "c", "d", "e", "f"].map(String::from).into(),
            ..Group::default()
        };
        let wall = Wall::measured(
            vec![group.clone()],
            2,
            18,
            Height::Low,
            None,
            |key, _| match key {
                "c" => 4,
                "f" => 3,
                _ => 2,
            },
        );
        assert_eq!(
            places(&wall),
            [
                ("a", 0, 0, 2),
                ("b", 1, 0, 2),
                ("c", 0, 2, 4),
                ("d", 1, 2, 4),
                ("e", 0, 6, 3),
                ("f", 1, 6, 3),
            ]
        );
        assert_eq!(wall.rows, 9);
        let next = wall.step(Some("d"), Code::Down, 18).unwrap();
        assert_eq!(next.key, "f");
        Wall::measured(vec![group], 2, 2, Height::Low, None, |_, _| {
            panic!("a scrolling list should measure only visible cards")
        });
    }

    // [screen.rows] Measuring a deep scroll costs at most one viewport
    // on each side, even in a long, filtered list.
    #[test]
    fn only_shelves_that_can_come_into_view_need_measurement() {
        for height in [Height::Three, Height::Low, Height::Tall] {
            let mut count = 0;
            let wall = Wall::measured(
                vec![group("s", 2000)],
                2,
                20,
                height,
                Some(Anchor::Selected("s1001")),
                |_, _| {
                    count += 1;
                    2
                },
            );
            assert!(count <= 42);
            for i in 990..=1012 {
                assert_eq!(wall.find(&format!("s{i}")).unwrap().rows, 2);
            }
        }
    }

    #[test]
    fn a_short_outside_group_meets_the_last_shelf_and_uses_only_its_lines() {
        let outside = Group {
            last: true,
            ..group("outside", 1)
        };
        let groups = vec![group("a", 2), outside];
        let wall = Wall::measured(groups, 2, 16, Height::Low, None, |_, _| 2);
        assert_eq!(
            places(&wall),
            [("a1", 0, 1, 2), ("a2", 1, 1, 2), ("outside1", 0, 4, 2)]
        );
        assert_eq!(wall.rows, 6);
    }

    // [screen.rows] [sessions.live]
    #[test]
    fn the_tall_grid_keeps_watching_short_sessions_without_blank_rows() {
        let outside = Group {
            last: true,
            ..group("outside", 1)
        };
        let wall = Wall::measured(
            vec![group("a", 2), outside],
            2,
            70,
            Height::Tall,
            None,
            |_, _| 2,
        );
        assert_eq!(wall.rows, 6);
        assert!(wall.places.iter().all(Place::is_tall));
    }

    #[test]
    fn tiles_are_as_high_as_the_pane_allows() {
        // The large window has four columns. What can wait stands beside the last tile.
        let wall = Wall::new(busy(), 4, 89, Height::Tall);
        let all = places(&wall);
        assert_eq!(all[..2], [("a1", 0, 1, 15), ("a2", 1, 1, 15)]);
        assert_eq!(all[4], ("a5", 0, 16, 15), "the rest of a group has no name");
        assert_eq!(all[7], ("b1", 0, 32, 15));
        let last = [
            ("c1", 0, 48, 15),
            ("outside1", 1, 48, 15),
            ("closed1", 2, 48, 1),
        ];
        assert_eq!(all[11..14], last);
        assert_eq!((all.len(), wall.rows), (13 + 14, 63));
        let named = [
            ("a", 0, 0),
            ("b", 0, 31),
            ("c", 0, 47),
            ("outside", 1, 47),
            ("closed", 2, 47),
        ];
        assert_eq!(names(&wall), named);
        // A lower one shows fewer rows of each. With 7 rows, a tile still shows some words.
        assert_eq!(
            places(&Wall::new(busy(), 4, 56, Height::Tall))[0],
            ("a1", 0, 1, 13)
        );
        assert_eq!(
            places(&Wall::new(busy(), 4, 32, Height::Tall))[0],
            ("a1", 0, 1, 7)
        );
        assert_eq!(
            places(&Wall::new(busy(), 4, 31, Height::Tall))[0],
            ("a1", 0, 1, 4)
        );
        assert_eq!(
            places(&Wall::new(busy(), 4, 56, Height::Low))[0],
            ("a1", 0, 1, 4)
        );

        // One column: four rows for each session, and the closed ones in what is left.
        let wall = Wall::new(busy(), 1, 65, Height::Low);
        let all = places(&wall);
        assert_eq!(all[..2], [("a1", 0, 1, 4), ("a2", 0, 5, 4)]);
        assert_eq!(all[12..14], [("outside1", 0, 52, 4), ("closed1", 0, 57, 1)]);
        assert_eq!((all.len(), wall.rows), (13 + 8, 65));

        // A low pane lets titles wrap, and the remaining groups follow the last card.
        let wall = Wall::new(busy(), 1, 34, Height::Low);
        let all = places(&wall);
        assert_eq!(all[..2], [("a1", 0, 1, 4), ("a2", 0, 5, 4)]);
        assert_eq!(all[12..], [("outside", 0, 51, 1), ("closed", 0, 52, 1)]);
        assert_eq!(wall.rows, 53);
    }

    #[test]
    fn closed_sessions_have_their_summaries_when_there_is_room() {
        let groups = || vec![group("a", 2), busy().pop().unwrap()];
        let wall = Wall::new(groups(), 4, 89, Height::Tall);
        let all = places(&wall);
        assert_eq!(all[..2], [("a1", 0, 1, 15), ("a2", 1, 1, 15)]);
        assert_eq!(all[2..4], [("closed1", 0, 17, 2), ("closed2", 1, 17, 2)]);
        assert_eq!(all[6], ("closed5", 0, 19, 2));
        assert_eq!((all.len(), wall.rows), (2 + 14, 25));
        // Without it they have a row each, beside the last tile and down to the end.
        let wall = Wall::new(groups(), 4, 24, Height::Tall);
        let all = places(&wall);
        assert_eq!(all[1..3], [("a2", 1, 1, 15), ("closed1", 2, 1, 1)]);
        assert_eq!((all.len(), all[15]), (2 + 14, ("closed14", 2, 14, 1)));
        let wall = Wall::new(groups(), 4, 12, Height::Tall);
        assert_eq!(places(&wall).last(), Some(&("closed11", 2, 11, 1)));
    }

    #[test]
    fn what_a_search_finds_has_three_rows_however_many_there_are() {
        for count in [1, 9, 40] {
            let wall = Wall::new(vec![group("a", count)], 4, 20, Height::Three);
            assert!(wall.places.iter().all(|place| place.rows == 3));
            assert_eq!(wall.places[0].top, 1);
        }
    }

    // [screen.rows]
    #[test]
    fn a_group_stands_beside_another_only_as_a_whole() {
        let wall = Wall::new(
            vec![group("a", 2), group("b", 2), group("c", 1)],
            4,
            40,
            Height::Tall,
        );
        let columns: Vec<_> = places(&wall)
            .iter()
            .map(|p| (p.0.to_owned(), p.1))
            .collect();
        let row = [("a1", 0), ("a2", 1), ("b1", 2), ("b2", 3), ("c1", 0)];
        assert_eq!(columns, row.map(|(key, column)| (key.to_owned(), column)));
        let wall = Wall::new(vec![group("a", 2), group("b", 3)], 4, 40, Height::Tall);
        assert_eq!(names(&wall), [("a", 0, 0), ("b", 0, 16)]);
    }

    #[test]
    fn arrows_lead_to_what_stands_there() {
        let wall = Wall::new(busy(), 4, 89, Height::Tall);
        let to = |from: &str, code| wall.step(Some(from), code, 40).map(|p| p.key.clone());
        let is = |key: &str| Some(key.to_owned());
        assert_eq!(to("a1", Code::Right), is("a2"));
        assert_eq!(to("a4", Code::Right), None);
        assert_eq!(to("a1", Code::Left), None);
        assert_eq!(to("a1", Code::Up), None);
        assert_eq!(
            to("a4", Code::Down),
            is("a7"),
            "the shelf below has three tiles"
        );
        assert_eq!(to("a7", Code::Up), is("a3"));
        assert_eq!(to("b3", Code::Down), is("closed1"));
        assert_eq!(to("closed1", Code::Down), is("closed2"));
        assert_eq!(to("closed2", Code::Up), is("closed1"));
        assert_eq!(to("closed1", Code::Up), is("b3"));
        assert_eq!(to("closed9", Code::Left), is("outside1"));
        assert_eq!(to("a1", Code::PageDown), is("b1"));
        assert_eq!(to("a1", Code::End), is("closed14"));
        assert_eq!(to("b2", Code::Home), is("a1"));
        assert_eq!(wall.step(None, Code::Down, 40).unwrap().key, "a1");
        assert_eq!(Wall::default().step(Some("a1"), Code::Down, 40), None);
    }

    fn any_groups() -> impl Strategy<Value = Vec<Group>> {
        let some = (0_usize..14, any::<bool>(), any::<bool>());
        proptest::collection::vec(some, 0..7).prop_map(|groups| {
            let all = groups.into_iter().enumerate();
            all.map(|(n, (count, list, last))| Group {
                list,
                last,
                ..group(&format!("g{n}-"), count)
            })
            .collect()
        })
    }

    proptest! {
        #[test]
        fn columns_fit_and_never_touch(cols in 0_u16..1_200, detail in any::<bool>()) {
            let columns = Columns::home(cols, detail);
            prop_assert_eq!(columns.main, Columns::home(cols, !detail).main);
            let all = positions(columns);
            for pair in all.windows(2) {
                prop_assert!(pair[0].0 + pair[0].1 + AROUND <= pair[1].0, "{all:?}");
            }
            if let Some((left, width)) = all.last().filter(|_| all.len() > 1) {
                prop_assert!(left + width < cols, "{all:?}");
            }
            for (left, width) in all.iter().skip(1) {
                let max = if !detail && cols < MANY { 2 * TILE.0 + AROUND } else { PREVIEW.2 };
                prop_assert!((COMPACT..=max).contains(width), "{left} {all:?}");
            }
        }

        #[test]
        fn nothing_in_the_wall_covers_anything_else(
            groups in any_groups(),
            across in 1_u16..6,
            room in 0_usize..100,
            height in proptest::sample::select(vec![Height::Tall, Height::Low, Height::Two, Height::Three]),
        ) {
            let count = |last| {
                let some = groups.iter().filter(move |g| g.last == last);
                some.map(|g| g.items.len()).sum::<usize>()
            };
            let (must, may) = (count(false), count(true));
            let wall = Wall::new(groups.clone(), across, room, height);
            let mut cells = std::collections::HashSet::new();
            for place in &wall.places {
                prop_assert!(place.column < across);
                prop_assert!(place.top + place.rows <= wall.rows);
                for y in place.top..place.top + place.rows {
                    prop_assert!(cells.insert((place.column, y)), "{place:?}");
                }
            }
            for (column, row, line) in &wall.names {
                prop_assert!(cells.insert((*column, *row)), "{line:?}");
            }
            // Everything that matters is there, and what can wait never makes it scroll.
            prop_assert!(wall.places.len() >= must);
            prop_assert!(wall.places.len() <= must + may.max(groups.len()));
            let first: Vec<_> = groups.iter().filter(|g| !g.last).cloned().collect();
            let alone = Wall::new(first, across, room, height);
            prop_assert!(wall.rows <= room.max(alone.rows + 1 + groups.len()));
            // Every item can be reached from the first one, and the way back is there, too.
            for place in &wall.places {
                for code in [Code::Up, Code::Down, Code::Left, Code::Right] {
                    if let Some(next) = wall.step(Some(&place.key), code, 20) {
                        prop_assert!(next.key != place.key);
                    }
                }
            }
        }
    }
}
