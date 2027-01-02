// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Sessions and missions use the same columns. Each heading stays above its
//! own viewport, including when both lists share the prompt's column.

use super::*;
use crate::columns::Anchor;

#[derive(Debug)]
pub(super) struct CardHeight {
    width: u16,
    limit: usize,
    rows: usize,
}

impl Grid {
    fn hide(&mut self) {
        // A tab or a reader may hide the grid for several frames. Keep
        // its position without retaining the cards or their hit targets.
        let offset = self.scroll.offset;
        if offset == 0 {
            self.first = None;
        } else if !self.wall.places.is_empty() {
            let places = &self.wall.places;
            let index = places
                .iter()
                .position(|p| p.top + p.rows > offset)
                .unwrap_or(places.len());
            self.first = Some((index, places.get(index).map_or(self.wall.rows, |p| p.top)));
        }
        self.area = 0..0;
        self.body = 0..0;
        self.wall = Wall::default();
    }

    // [screen.rows] A card above the selection can shrink while the reader
    // is open. Keep the highlight on the same line on return. A wheel
    // scroll follows the first visible card instead.
    fn keep_line(&mut self, wall: &Wall, selected: Option<&str>) {
        let offset = self.scroll.offset;
        if !self.scroll.free
            && let Some((key, column, top)) = &self.at
            && Some(key.as_str()) == selected
            && let Some(after) = wall.find(key)
            && *column == after.column
            && offset <= *top
        {
            self.scroll.offset = after.top.saturating_sub(top - offset);
        }
        if (self.scroll.free || selected.is_none())
            && let Some((index, top)) = self.first
        {
            let Some(after) = wall.places.get(index) else {
                self.scroll.offset = wall.rows;
                return;
            };
            self.scroll.offset = if offset < top {
                after.top.saturating_sub(top - offset)
            } else {
                after.top + (offset - top).min(after.rows.saturating_sub(1))
            };
        }
    }
}

impl Screen {
    pub(super) fn grid(&self, which: Which) -> &Grid {
        if which == Which::Missions {
            &self.missions
        } else {
            &self.tiles
        }
    }

    pub(super) fn in_grid(&self, which: Which) -> bool {
        matches!(which, Which::Sessions | Which::Missions)
            && (self.has_tiles()
                || self.cols >= 27
                    && self.rows >= 12
                    && self.known
                    && self.help.is_none()
                    // Search uses the full column for the field, chapter
                    // matches, and their continuations.
                    && !self.parts[Which::Sessions as usize].open()
                    && !self.starting())
    }

    pub(super) fn mission_detail(&self) -> bool {
        self.focus == Which::Missions
            && self.in_grid(self.focus)
            && self.parts[Which::Missions as usize].inspected().is_some()
    }

    pub(super) fn compact_usage(&self) -> bool {
        (self.tab.is_none() || self.overview())
            && self.in_grid(Which::Sessions)
            && (!self.has_tiles() || self.rows < 28)
            && !self.parts[Which::Usage as usize].open()
            && self.parts[Which::Usage as usize].inspected().is_none()
    }

    /// Find the space between the last request and Usage. Stack pins Usage at
    /// the bottom. Remove its padding so it can't intercept hits on the grids.
    fn between(&mut self) -> Range<u16> {
        let mut top = 0;
        let mut bottom = self.high();
        for row in &self.frame.rows {
            if row.spots.is_empty()
                && row.form == Form::Row
                && row.tap.is_none()
                && row.cursor.is_none()
            {
                continue;
            }
            if matches!(row.which, Which::Prompt | Which::Queue) {
                top = row.y + 1;
            } else {
                bottom = bottom.min(row.y);
            }
        }
        let space = top..bottom;
        self.frame.rows.retain(|r| !space.contains(&r.y));
        space
    }

    pub(super) fn draw_grids(&mut self) {
        self.tiles.hide();
        self.missions.hide();
        if !self.known {
            return;
        }
        let (first, across, space) = if let Some((first, across)) = self.columns.tiles {
            (first, across, 0..self.high())
        } else if self.in_grid(Which::Sessions)
            && !self.has_tiles()
            && !self.mission_detail()
            && !self.alone
            && !self.board
            && (self.tab != Some(Which::Usage) || self.overview())
        {
            let (first, across) = self.columns.inline();
            (first, across, self.between())
        } else {
            return;
        };
        let margins = if across == 1 {
            first
        } else {
            first.over(across)
        };
        let section = |which: Which| {
            let part = &self.parts[which as usize];
            let cx = self.cx(which);
            let mut tiles = part.tiles(&self.home, &cx);
            let width = margins.width;
            let cx = Cx {
                width,
                focused: cx.focused && !self.mission_detail(),
                ..cx
            };
            let head = part.head(&self.home, &cx).or_else(|| {
                tiles
                    .groups
                    .iter()
                    .any(|g| !g.items.is_empty())
                    .then(|| Head::of(which))
            });
            let Some(head) = head.filter(|_| self.on_page(which)) else {
                return Section::default();
            };
            let mut above = self.section_head(which, head, &cx);
            let folded = self.folded(which);
            if folded {
                tiles = Tiles::default();
            }
            let selected = cx.focused && (folded || which == Which::Missions && tiles.at.is_none());
            let middle = above.len() / 2;
            above[middle].marked = selected;
            // Give search the bottom rule of a tall heading while it is open.
            if !tiles.field.is_empty() && above.len() == 3 {
                above.pop();
            }
            // Folded groups can share a last row. Their hidden contents
            // should not take space away from the other section.
            let across = usize::from(across);
            let last = tiles.groups.iter().filter(|g| g.last).count();
            let shelves = tiles
                .groups
                .iter()
                .filter(|g| !g.last)
                .map(|g| g.items.len().div_ceil(across) * 2 + usize::from(g.name.is_some()))
                .sum::<usize>()
                + last.div_ceil(across);
            let above = above
                .into_iter()
                .map(|line| (margins, line))
                .chain(tiles.field.drain(..).map(|line| (first, line)))
                .collect();
            Section {
                tiles,
                above,
                shelves,
            }
        };
        let sessions = section(Which::Sessions);
        let missions = section(Which::Missions);
        let split = sessions.split(&missions, space.len(), self.focus);
        let mut mid = space.start.saturating_add(split as u16);
        self.draw_section(Which::Sessions, first, across, space.start..mid, sessions);
        // Let missions follow the last session even when both lists fit.
        let used = self.tiles.wall.rows;
        if !missions.above.is_empty() && used < self.tiles.body.len() {
            mid = self.tiles.body.start + used as u16;
            self.tiles.area.end = mid;
            self.tiles.body.end = mid;
        }
        self.draw_section(Which::Missions, first, across, mid..space.end, missions);
    }

    fn draw_section(
        &mut self,
        which: Which,
        first: Margins,
        across: u16,
        area: Range<u16>,
        section: Section,
    ) {
        if area.is_empty() || section.above.is_empty() {
            return;
        }
        let rows = area
            .start
            .saturating_add(section.above.len() as u16)
            .min(area.end)..area.end;
        let height = if section.tiles.low {
            Height::Three
        } else if rows.len() < 3 {
            Height::Two
        } else if which == Which::Sessions
            && self.has_tiles()
            && Columns::high(self.cols, self.rows)
        {
            Height::Tall
        } else {
            Height::Low
        };
        let cx = self.cx(which);
        let focused = cx.focused && !self.mission_detail();
        let scroll = &self.grid(which).scroll;
        let anchor = section
            .tiles
            .at
            .as_deref()
            .filter(|_| focused && !scroll.free)
            .map(Anchor::Selected)
            .or_else(|| {
                // [screen.rows] Measure the visible positions in the new
                // list. The first key in the old one could be a folded
                // group which has moved to the end of the new one.
                self.grid(which).first.map(|(i, _)| Anchor::Position(i))
            });
        let grid = if which == Which::Missions {
            &mut self.missions
        } else {
            &mut self.tiles
        };
        let place = |groups, part: &dyn Part, anchor: Option<Anchor<'_>>| {
            // Reuse the measured lines for the paint pass.
            let mut cards = HashMap::new();
            let mut heights = HashMap::new();
            let wall = Wall::measured(groups, across, rows.len(), height, anchor, |key, rows| {
                let mut lines = part.tile(
                    key,
                    &self.home,
                    &Cx {
                        rows: rows as u16,
                        ..cx
                    },
                );
                while lines
                    .last()
                    .is_some_and(|line| line.left.is_empty() && line.right.is_empty())
                {
                    lines.pop();
                }
                let mut count = lines.len();
                if !section.tiles.low {
                    // [screen.rows] Keep the measured space for cards in view.
                    // A tall card also leaves room for the first transcript.
                    let width = cx.width;
                    let limit = rows;
                    if let Some(old) = grid
                        .heights
                        .get(key)
                        .filter(|h| h.width == width && h.limit == limit)
                    {
                        count = old.rows;
                    } else if limit >= crate::tiles::LOWEST {
                        count = count.max(crate::tiles::LOWEST);
                    }
                    heights.insert(
                        key.to_owned(),
                        CardHeight {
                            width,
                            limit,
                            rows: count,
                        },
                    );
                }
                // Reflow only a longer update at the actual shelf height.
                if lines.len() <= count {
                    cards.insert(key.to_owned(), lines);
                }
                count
            });
            (wall, cards, heights)
        };
        let part = self.parts[which as usize].as_mut();
        let (mut wall, mut cards, mut heights) = place(section.tiles.groups, part, anchor);
        let mut at = section.tiles.at.filter(|key| wall.find(key).is_some());
        if focused && at.is_none() && which == Which::Sessions {
            let (column, top) = grid
                .at
                .as_ref()
                .map_or((0, grid.scroll.offset), |at| (at.1, at.2));
            if let Some(key) = wall.near(column, top).map(|near| near.key.clone()) {
                part.go_to(&key, &self.home, &cx);
                // A folded group with the highlight stands among the others, so the tiles can move.
                (wall, cards, heights) = place(
                    part.tiles(&self.home, &cx).groups,
                    part,
                    Some(Anchor::Selected(&key)),
                );
                at = Some(key);
            }
        }
        if !heights.is_empty() {
            grid.heights = heights;
        }
        let at = at.filter(|_| focused);
        grid.keep_line(&wall, at.as_deref());
        grid.at = at
            .as_ref()
            .and_then(|key| wall.find(key))
            .map(|p| (p.key.clone(), p.column, p.top));
        let tile = |key: &str, rows| {
            let mut lines = cards
                .remove(key)
                .unwrap_or_else(|| part.tile(key, &self.home, &Cx { rows, ..cx }));
            // Measure the words first. Only then extend a short card's ground
            // and hit area to its neighbor's height. Group labels stay one row.
            if let Some(first) = lines
                .first()
                .filter(|line| line.key == key && line.tap.is_some())
            {
                let ground = first.ground;
                lines.resize_with(usize::from(rows), || Line {
                    ground,
                    ..Line::blank()
                });
            }
            lines
        };
        self.frame.tiles(
            (which, first, area.start, rows.clone()),
            (section.above, &wall),
            at.as_deref(),
            &mut grid.scroll,
            tile,
        );
        grid.area = area;
        grid.body = rows;
        grid.wall = wall;
    }

    pub(super) fn go_to(&mut self, which: Which, tile: &str) {
        let cx = self.cx(which);
        self.parts[which as usize].go_to(tile, &self.home, &cx);
    }

    pub(super) fn go_back(&mut self) {
        let back = self.back.take().unwrap_or(Which::Prompt);
        self.let_go();
        self.parts[self.focus as usize].leave();
        self.focus = back;
        self.keep_focus();
    }

    pub(super) fn walk(&mut self, which: Which, code: Code) -> bool {
        if !matches!(
            code,
            Code::Up
                | Code::Down
                | Code::Left
                | Code::Right
                | Code::Home
                | Code::End
                | Code::PageUp
                | Code::PageDown
        ) {
            return false;
        }
        let grid = self.grid(which);
        let at = grid.at.as_ref().map(|at| at.0.as_str());
        let from_head = which == Which::Missions && at.is_none();
        let to = grid.wall.step(at, code, grid.body.len());
        if from_head && code == Code::Up {
            self.step(false);
        } else if let Some(key) = to.map(|place| place.key.clone()) {
            self.go_to(which, &key);
        } else if code == Code::Up
            && which == Which::Missions
            && self
                .home
                .missions
                .iter()
                .any(|m| m.state == vapor_proto::home::MissionState::Archived)
        {
            self.go_to(which, HEAD);
        } else if self.has_tiles()
            && (code == Code::Left || code == Code::Up && which == Which::Sessions)
        {
            self.go_back();
        } else if matches!(code, Code::Up | Code::Down) {
            self.step(code == Code::Down);
        } else if which == Which::Missions && code == Code::Right {
            return false;
        }
        true
    }
}

#[derive(Default)]
struct Section {
    tiles: Tiles,
    above: Vec<(Margins, Line)>,
    shelves: usize,
}

impl Section {
    /// Share about two thirds of a busy screen with sessions. If either
    /// collection fits in less, give the spare rows to the other one.
    fn split(&self, missions: &Self, room: usize, focus: Which) -> usize {
        if self.above.is_empty() {
            return 0;
        }
        if missions.above.is_empty() {
            return room;
        }
        let rows = room.saturating_sub(self.above.len() + missions.above.len());
        if rows < 4 && matches!(focus, Which::Missions | Which::Sessions) {
            return if focus == Which::Missions { 0 } else { room };
        }
        // A shelf of missions needs both its title and its update.
        let share = rows.div_ceil(6) * 2;
        let shelves = self.shelves + missions.shelves;
        let mission_rows = if self.shelves == 0 {
            rows
        } else if missions.shelves == 2 && rows >= 7 {
            // Keep a single shelf anchored above Usage when a request arrives,
            // leaving at least three rows for a session and its group name.
            4
        } else if rows >= shelves {
            // Share spare rows in proportion to the shelves. Round toward
            // the shorter list so its last update is more likely to fit.
            let share = (rows - shelves) * missions.shelves;
            let extra = if missions.shelves <= self.shelves {
                share.div_ceil(shelves)
            } else {
                share / shelves
            };
            missions.shelves + extra.min(missions.shelves)
        } else {
            missions
                .shelves
                .min(share.max(rows.saturating_sub(self.shelves)))
        };
        room.saturating_sub(missions.above.len() + mission_rows)
    }
}
