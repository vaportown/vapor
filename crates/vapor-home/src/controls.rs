// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Controls for the row above the footer. Every host draws and hits the same cells.

use crate::layout::Scroll;
use crate::view::{Line, Piece, Tap, Tone};
use vapor_proto::home::{HomeRequest, Wake, WakeMode, WakeSupport};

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
