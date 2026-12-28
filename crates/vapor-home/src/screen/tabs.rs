// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! In a narrow pane the three lists share one place below the prompt.
//! The tab strip and a count of requests out of view stay within reach while scrolling.

use super::{ALL, NAMES, Screen};
use crate::layout::{Region, Scroll};
use crate::view::{Form, Head, Line, Piece, Tone, Which};

pub(super) const KEY: &str = "tabs";
const PAGES: [Which; 3] = [Which::Sessions, Which::Missions, Which::Usage];

impl Screen {
    pub(super) fn tab_for_width(&self) -> Option<Which> {
        if !(27..=50).contains(&self.cols)
            || self.rows < 12
            || !self.known
            || crate::picker::restricted(&self.home)
            || self.help.is_some()
            || self.starting()
            || self.focus == Which::Setup
        {
            return None;
        }
        if PAGES.contains(&self.focus) {
            return Some(self.focus);
        }
        self.tab
            .or_else(|| PAGES.into_iter().find(|&which| self.shows(which)))
            .or(Some(Which::Usage))
    }

    pub(super) fn tab_rows(&self) -> u16 {
        if self.tab.is_none() {
            0
        } else if self.rows < 18 {
            1
        } else {
            2
        }
    }

    /// On a tall phone show both lists until someone chooses a tab.
    pub(super) fn overview(&self) -> bool {
        self.tab.is_some()
            && self.rows >= 24
            && matches!(self.focus, Which::Prompt | Which::Queue)
            && !self.parts[Which::Queue as usize].open()
            && !self.parts[Which::Usage as usize].open()
    }

    pub(super) fn on_page(&self, which: Which) -> bool {
        !PAGES.contains(&which) || self.tab.is_none_or(|page| page == which) || self.overview()
    }

    pub(super) fn tab_parts(&mut self, page: Which) -> Vec<(Which, Vec<Line>)> {
        // The frame scrolls whole lists. The row count for Page Down and for
        // graphs stays that of the visible pane.
        self.rooms[Which::Sessions as usize] = Some(u16::MAX);
        self.rooms[Which::Missions as usize] = Some(u16::MAX);
        self.rooms[Which::Usage as usize] = Some(self.room);
        // The selected grid needs the space below the prompt. Setup and the
        // queue remain reachable with the arrow keys and return on Esc.
        let grid = self.focus == page && self.in_grid(page);
        let draw = |which| {
            if !self.on_page(which) || grid && which != page {
                return (which, Vec::new());
            }
            let mut lines = self.lines(which);
            // An expanded queue keeps its place when focus leaves. Only an
            // answer returned to its author can share the chosen list.
            if which == Which::Queue && self.focus != Which::Queue {
                if self.overview() && self.room < 20 {
                    lines.retain(|l| !crate::layout::is_blank(l));
                }
                let full = self.parts[which as usize].open();
                let returned = full && lines.iter().any(|l| l.key == crate::queue::FINISHED);
                if (self.focus == page || self.room < 14 && !full) && !returned {
                    lines.clear();
                }
            }
            if which == page && lines.is_empty() && !(self.in_grid(page) && self.shows(page)) {
                let hint = match page {
                    Which::Sessions => "Type a prompt to start a session.",
                    Which::Missions if self.home.models.is_empty() => {
                        "Missions need a subscription login."
                    }
                    Which::Missions => "Use @mission in the prompt to start a mission.",
                    _ => return (which, lines),
                };
                lines = Head::of(page).rows(self.columns.main.width, false, false);
                let width = usize::from(self.columns.main.width);
                for text in crate::view::wrap(hint, width, 0) {
                    lines.push(Line::new("empty", vec![Piece::new(Tone::Dim, text)]));
                }
            }
            (which, lines)
        };
        ALL[1..].iter().copied().map(draw).collect()
    }

    /// Each label and the symbol above it have the same full-width hit area.
    pub(super) fn draw_tabs(&mut self) {
        let Some(active) = self.tab else { return };
        let width = usize::from(self.cols);
        let span = (width + 3) / 3;
        for y in self.rows - self.tab_rows()..self.rows {
            let label = y == self.rows - 1;
            let button = |which: Which| {
                let head = Head::of(which);
                let selected = which == active && !self.overview();
                let text = if label {
                    head.name.to_owned()
                } else if let Piece::Text { text, .. } = head.sign {
                    if selected {
                        format!("─ {text} ─")
                    } else {
                        text
                    }
                } else {
                    String::new()
                };
                let cells = if which == Which::Usage {
                    width - 2 * span
                } else {
                    span
                };
                let tone = match (selected, label) {
                    (true, true) => Tone::On,
                    (true, false) | (false, true) => Tone::Title,
                    _ => Tone::Dim,
                };
                Piece::tap(tone, format!("{text:^cells$}"), NAMES[which as usize])
            };
            let line = Line {
                form: Form::Foot,
                ..Line::new(KEY, PAGES.into_iter().map(button).collect())
            };
            self.frame
                .foot(Region::Main, self.columns.main, y, (Which::Prompt, line));
        }
    }

    /// Changing lists never activates the highlighted row.
    pub(super) fn switch_tab(&mut self, name: &str) {
        let Some(page) = PAGES.into_iter().find(|w| NAMES[*w as usize] == name) else {
            return;
        };
        self.tab = Some(page);
        self.scroll = Scroll::default();
        self.side.pointed = None;
        self.hush();
        if self.shows(page) {
            self.move_from(page, crate::view::From::Tab);
        } else {
            self.move_to(Which::Prompt);
        }
    }
}
