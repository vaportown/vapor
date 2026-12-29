// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Controls shared by every host. The keys follow the same cells as a tap.

use crate::layout::Scroll;
use crate::view::{Code, Line, Piece, Tap, Tone};
use vapor_proto::home::{HomeRequest, Wake, WakeMode, WakeSupport};

/// Pack the buttons into rows. Width includes the padding at both ends.
pub(crate) fn pill_rows(pills: Vec<Piece>, width: usize, thumbs: bool) -> Vec<Line> {
    let mut rows: Vec<Line> = Vec::new();
    let mut used = 0;
    for pill in pills {
        let wide = pill.width();
        if let Some(row) = rows.last_mut()
            && used + 2 + wide <= width
        {
            row.left.push(Piece::new(Tone::Text, "  "));
            row.left.push(pill);
            used += 2 + wide;
        } else {
            if thumbs {
                rows.push(Line::blank());
            }
            rows.push(Line::new("", vec![pill]));
            used = wide;
        }
    }
    rows
}

/// A group of choices in reading order. A label can take several lines, and a
/// narrow pane can leave a blank line between rows for a thumb.
pub(crate) struct ChoiceRows<'a> {
    buttons: Vec<Button<'a>>,
    on: Option<usize>,
}

struct Button<'a> {
    tap: &'a Tap,
    row: usize,
    left: usize,
    right: usize,
}

fn pill(piece: &Piece) -> Option<(&Tap, bool)> {
    match piece {
        Piece::Text {
            text,
            tone,
            tap: Some(tap),
        } if crate::layout::is_pill(text) => Some((tap, *tone == Tone::On)),
        _ => None,
    }
}

impl<'a> ChoiceRows<'a> {
    pub fn new(lines: &'a [Line]) -> Self {
        let mut buttons: Vec<Button<'_>> = Vec::new();
        let mut on = None;
        for (row, line) in lines.iter().enumerate() {
            // The first pill borrows a cell from the left margin.
            let mut x = usize::from(line.indent) + 1;
            for (i, piece) in line.left.iter().enumerate() {
                let width = piece.width();
                if let Some((tap, selected)) = pill(piece) {
                    x -= usize::from(i == 0);
                    if buttons.last().is_none_or(|last| last.tap != tap) {
                        if selected {
                            on = Some(buttons.len());
                        }
                        buttons.push(Button {
                            tap,
                            row,
                            left: x,
                            right: x + width,
                        });
                    }
                }
                x += width;
            }
        }
        Self { buttons, on }
    }

    pub fn tap(&self, index: usize) -> &'a Tap {
        self.buttons[index].tap
    }

    /// Up and Down move between these choices before they leave the group.
    pub fn wraps(&self) -> bool {
        self.buttons.first().map(|b| b.row) != self.buttons.last().map(|b| b.row)
    }

    /// Start a detail at its title. Follow the first button back up only if
    /// it would stay below the fold. Otherwise a redraw would change the mark.
    pub fn row_to_show(
        lines: impl Iterator<Item = &'a Line>,
        at_top: bool,
        room: usize,
    ) -> Option<usize> {
        let mut first = true;
        for (row, line) in lines.enumerate() {
            for (_, selected) in line.left.iter().filter_map(pill) {
                if selected {
                    return (!first || (!at_top && row >= room)).then_some(row);
                }
                first = false;
            }
        }
        None
    }

    /// Follow the center of the current choice to the nearest span on the next
    /// row. At an edge the surrounding list gets the key.
    pub fn step(&self, code: Code) -> Option<usize> {
        self.neighbor(code, None, false)
    }

    /// The model list cycles and keeps its column past a short row or Mission.
    pub fn cycle(&self, code: Code, column: &mut Option<usize>) -> Option<&'a Tap> {
        let to = self.neighbor(code, *column, true)?;
        if let Some(on) = self.on {
            let here = &self.buttons[on];
            column.get_or_insert(here.left + here.right);
        }
        Some(self.tap(to))
    }

    fn neighbor(&self, code: Code, column: Option<usize>, cycle: bool) -> Option<usize> {
        let down = match code {
            Code::Down => true,
            Code::Up => false,
            _ => return None,
        };
        let first = self.buttons.first()?;
        let last = self.buttons.last()?;
        let Some(on) = self.on else {
            // A sensitive request starts without a selection. Down can enter a
            // wrapped group, and single-row groups keep their usual shortcuts.
            return match (cycle, down) {
                (true, false) => Some(self.buttons.len() - 1),
                (true, true) => Some(0),
                (false, _) => (down && self.wraps()).then_some(0),
            };
        };
        let here = &self.buttons[on];
        let row = if down {
            self.buttons.iter().find(|b| b.row > here.row)
        } else {
            self.buttons.iter().rfind(|b| b.row < here.row)
        };
        let row = row
            .or_else(|| cycle.then_some(if down { first } else { last }))?
            .row;
        // Doubled coordinates keep half-cell centers exact. Ties go left.
        let x = column.unwrap_or(here.left + here.right);
        self.buttons
            .iter()
            .enumerate()
            .filter(|(_, b)| b.row == row)
            .min_by_key(|(_, b)| x.abs_diff(x.clamp(2 * b.left, 2 * b.right)))
            .map(|(i, _)| i)
    }
}

pub(crate) const PAGES: &str = "pages";

/// Only rows that can scroll count toward the page size. Keep one row in
/// common so a section heading can never hide the first line of a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pages {
    first: usize,
    visible: usize,
    last: usize,
}

impl Pages {
    pub fn new(total: usize, visible: usize, first: usize) -> Option<Self> {
        (visible > 0 && total > visible).then(|| Self {
            first,
            visible,
            last: total - visible,
        })
    }

    pub fn controls(self, width: u16) -> Option<Line> {
        if width < 6 {
            return None;
        }
        let button = |label, small, enabled| {
            let tone = if enabled { Tone::Title } else { Tone::Dim };
            let words = if width < 12 { small } else { label };
            Piece::tap(tone, format!(" {words} "), label)
        };
        let above = self.first != 0;
        let below = self.first < self.last;
        let mut buttons = vec![button("Prev", "↑", above), button("Next", "↓", below)];
        if width >= 22 {
            buttons.insert(0, button("Top", "Top", above));
            buttons.push(button("End", "End", below));
        }
        let position = format!(
            " {}-{}/{} ",
            self.first + 1,
            self.first + self.visible,
            self.last + self.visible
        );
        if buttons.iter().map(Piece::width).sum::<usize>() + position.len() <= width.into() {
            buttons.push(Piece::new(Tone::Dim, position));
        }
        Some(Line::new(PAGES, buttons))
    }

    pub fn go(self, scroll: &mut Scroll, action: &str) {
        let step = self.visible.saturating_sub(1).max(1);
        let offset = match action {
            "Top" => 0,
            "Prev" => self.first.saturating_sub(step),
            "Next" => self.first.saturating_add(step).min(self.last),
            "End" => self.last,
            _ => return,
        };
        *scroll = Scroll {
            offset,
            free: true,
            tapped: None,
        };
    }
}

pub(crate) const AWAKE: &str = "keep-awake";
pub(crate) const UNLOCKED: &str = "keep-unlocked";

/// The label and the four cells of the switch are one target, with or without pictures.
fn toggle(label: &str, on: bool, target: &str) -> [Piece; 2] {
    let tone = if on { Tone::Good } else { Tone::Dim };
    [
        Piece::tap(Tone::Title, label, target),
        Piece::Switch {
            on,
            tone,
            tap: Some(Tap(target.into())),
        },
    ]
}

pub(crate) const SETTINGS: &str = "open-settings";

// [screen.foot] Preserve both wake controls when the pane is narrow.
pub(crate) fn home(state: Wake, room: u16, settings: bool) -> Option<Line> {
    if settings {
        for label in [" F4 Settings ", " Settings "] {
            let Some(width) = room.checked_sub(label.len() as u16) else {
                continue;
            };
            let mut row = match wake(state, width) {
                Some(row) => row,
                None if state.support == WakeSupport::Unavailable
                    || wake(state, room).is_none() =>
                {
                    Line::new(SETTINGS, vec![])
                }
                None => continue,
            };
            row.left.push(Piece::tap(Tone::Title, label, SETTINGS));
            return Some(row);
        }
    }
    wake(state, room)
}

/// Size both labels together so turning on the first switch never moves it.
pub(crate) fn wake(wake: Wake, width: u16) -> Option<Line> {
    if wake.support == WakeSupport::Unavailable {
        return None;
    }
    let display = wake.support == WakeSupport::Display;
    let on = wake.mode != WakeMode::Automatic;
    let lit = wake.mode == WakeMode::Unlocked;
    for (system, screen) in [
        ("F12 Keep awake ", "⇧F12 Keep unlocked "),
        ("Keep awake ", "Keep unlocked "),
        ("Awake ", "Unlocked "),
        ("Awake", "Unlocked"),
    ] {
        let mut left = Vec::from(toggle(system, on, AWAKE));
        if display {
            left.push(Piece::new(Tone::Dim, " "));
            left.extend(toggle(screen, lit, UNLOCKED));
        }
        if left.iter().map(Piece::width).sum::<usize>() <= width.into() {
            if !on {
                left.truncate(2);
            }
            // A changed switch must settle again before taking another tap.
            return Some(Line::new(format!("wake-{:?}", wake.mode), left));
        }
    }
    None
}

pub(crate) fn wake_request(wake: Wake, action: &str) -> Option<HomeRequest> {
    use WakeMode::{Automatic, Awake, Unlocked};
    let from = wake.mode;
    let to = match (action, from) {
        (AWAKE, Automatic) | (UNLOCKED, Unlocked) => Awake,
        (AWAKE, _) => Automatic,
        (UNLOCKED, Awake) => Unlocked,
        _ => return None,
    };
    wake.allows(to).then_some(HomeRequest::SetWake { from, to })
}
