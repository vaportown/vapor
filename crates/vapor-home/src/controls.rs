// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Controls shared by every host. The keys follow the same cells as a tap.

use crate::layout::Scroll;
use crate::view::{Code, Line, Piece, ScrollBy, Tap, Tone};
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

    /// Enter from the text below at the leftmost button on the nearest row.
    /// A group without a default uses just the row for its focus mark.
    pub fn bottom_left(lines: &'a [Line]) -> Option<(usize, &'a Tap)> {
        lines.iter().enumerate().rev().find_map(|(row, line)| {
            let (tap, _) = line.left.iter().find_map(pill)?;
            Some((row, tap))
        })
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
                (false, _) => (down && first.row != last.row).then_some(0),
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

/// Only numbered text rows can anchor a page after a tap or wheel scroll.
pub(crate) fn page_key(key: &str) -> Option<(&str, usize)> {
    let (rows, first) = key.rsplit_once('/')?;
    Some((rows, first.parse().ok()?))
}

/// [screen.widths] A reader with choices above its text. Leave the text at
/// either end. Reversing direction there returns to the same end, so holding
/// an arrow never takes the reader all the way around again.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum PageFocus {
    /// Preserve saved (row, width) pairs. The row past the end reaches the choices.
    Row(usize, u16),
    /// The buttons above the page. Down returns to the row the reader left.
    Above { row: usize, width: u16 },
}

impl PageFocus {
    /// A different width changes the line breaks. Start at the first line.
    pub fn row(self, width: u16, len: usize) -> usize {
        match self {
            Self::Row(row, w) if w == width => row.min(len),
            Self::Above { width: w, .. } if w == width => len,
            _ => 0,
        }
    }

    /// A tap on a button or field can come from any page.
    pub fn above(self, width: u16) -> Self {
        let row = match self {
            Self::Row(row, w) | Self::Above { row, width: w } if w == width => row,
            _ => 0,
        };
        Self::Above { row, width }
    }

    /// Let the buttons handle their own rows before crossing into the text.
    pub fn step(self, down: bool, width: u16, len: usize, page: usize) -> Self {
        if let Self::Above { row, width: w } = self
            && w == width
        {
            return if down {
                Self::Row(row.min(len.saturating_sub(1)), width)
            } else {
                self
            };
        }
        let row = self.row(width, len);
        if down {
            Self::Row(((row / page + 1) * page).min(len), width)
        } else if row == 0 {
            Self::Above { row: 0, width }
        } else {
            Self::Row((row - 1) / page * page, width)
        }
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
    const UP: &'static str = "↑";
    const DOWN: &'static str = "↓";

    /// A question can share a pane with either size of page button.
    pub fn has_label(words: &str) -> bool {
        matches!(words, Self::UP | Self::DOWN) || Self::button(words).is_some()
    }

    pub fn at_top(self) -> bool {
        self.first == 0
    }

    pub fn at_end(self) -> bool {
        self.first == self.last
    }

    pub fn range(self) -> std::ops::Range<usize> {
        self.first..self.first + self.visible
    }

    pub fn new(total: usize, visible: usize, first: usize) -> Option<Self> {
        (visible > 0 && total > visible).then(|| Self {
            first: first.min(total - visible),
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
        let above = !self.at_top();
        let below = !self.at_end();
        let mut buttons = vec![
            button("Prev", Self::UP, above),
            button("Next", Self::DOWN, below),
        ];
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

    pub fn button(action: &str) -> Option<ScrollBy> {
        Some(match action {
            "Top" => ScrollBy::Top,
            "Prev" => ScrollBy::Prev,
            "Next" => ScrollBy::Next,
            "End" => ScrollBy::End,
            _ => return None,
        })
    }

    pub fn destination(self, by: ScrollBy) -> usize {
        let step = self.visible.saturating_sub(1).max(1);
        match by {
            ScrollBy::Top => 0,
            ScrollBy::Prev => self.first.saturating_sub(step),
            ScrollBy::Next => self.first.saturating_add(step).min(self.last),
            ScrollBy::End => self.last,
            ScrollBy::Lines(n) => self
                .first
                .saturating_add_signed(isize::from(n))
                .min(self.last),
        }
    }

    pub fn go(self, scroll: &mut Scroll, action: &str) {
        let Some(by) = Self::button(action) else {
            return;
        };
        *scroll = Scroll {
            offset: self.destination(by),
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
pub(crate) const SETTINGS_BUTTON: &str = " F4 Settings ";

// [screen.foot] Preserve both wake controls when the pane is narrow.
pub(crate) fn home(state: Wake, room: u16, settings: bool) -> Option<Line> {
    if settings {
        for label in [SETTINGS_BUTTON, " Settings "] {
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
