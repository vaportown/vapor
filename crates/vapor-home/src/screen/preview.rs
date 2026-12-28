// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Review a display preference against the screen the person is using.
//! The comparison never sends input to either side. Both start at the same
//! fitted frame, including the search, scroll position and pending answers.

use super::*;
use crate::appearance::{Change, Report, Style, fit, same_behavior, tap_session};
use crate::view::CellWidth;
use std::io::{self, Read};
use std::path::Path;
use vapor_os::private_file;

const CHOICES: [Style; 3] = [Style::Default, Style::Checks, Style::Pull];

impl Style {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Checks => "checks",
            Self::Pull => "pull",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        CHOICES.into_iter().find(|choice| choice.name() == name)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Checks => "PR checks",
            Self::Pull => "PR number",
        }
    }

    /// Only read the preference. CLI clients need no access to the saved draft.
    pub fn read(dir: &Path) -> io::Result<(Self, bool)> {
        let file = match private_file::open_regular(&dir.join("session-layout")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((Self::Default, false));
            }
            result => result?,
        };
        if !private_file::owned_private_regular(&file)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut name = String::new();
        file.take(32).read_to_string(&mut name)?;
        let keep_model = name.ends_with(":keep");
        let style = Self::named(name.strip_suffix(":keep").unwrap_or(&name))
            .filter(|style| !keep_model || *style != Self::Default)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok((style, keep_model))
    }

    pub(crate) fn store(self, dir: &Path, keep_model: bool) -> io::Result<()> {
        if !dir.exists() {
            private_file::create_dir(dir, true)?;
        }
        let mut name = self.name().to_owned();
        if keep_model && self != Self::Default {
            name.push_str(":keep");
        }
        Saved::replace(&dir.join("session-layout"), name.as_bytes())
    }
}

#[derive(Default)]
pub(super) struct Layout {
    style: Style,
    keep_model: bool,
    review: Option<Review>,
    write: Option<(Style, bool)>,
    saving: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Changes,
    Before,
    After,
}

#[derive(Default)]
struct Review {
    choice: Style,
    keep_model: bool,
    page: Page,
    scroll: Scroll,
    inspected: Option<String>,
    can_apply: bool,
    since: Option<u64>,
}

impl Review {
    fn selected(&self) -> (Style, bool) {
        (
            self.choice,
            self.choice != Style::Default && self.keep_model,
        )
    }

    fn select(&mut self, choice: Style) {
        self.choice = choice;
        self.inspected = None;
        self.page = Page::Changes;
        self.scroll = Scroll::default();
        self.since = None;
    }

    fn step(&mut self, delta: isize) {
        let at = CHOICES.iter().position(|c| *c == self.choice).unwrap_or(0);
        let next = (at as isize + delta).rem_euclid(CHOICES.len() as isize);
        self.select(CHOICES[next as usize]);
    }

    fn inspect_next(&mut self, frame: &Frame, backwards: bool) {
        // All lines of a tile open the same session. Step over it once.
        let mut seen = std::collections::HashSet::new();
        let mut ids: Vec<_> = session_targets(frame)
            .filter(|id| seen.insert(*id))
            .collect();
        if ids.is_empty() {
            self.inspected = None;
            return;
        }
        if backwards {
            ids.reverse();
        }
        let index = ids
            .iter()
            .position(|id| Some(*id) == self.inspected.as_deref())
            .map_or(0, |i| (i + 1) % ids.len());
        self.inspected = Some(ids[index].to_owned());
    }

    fn compare(&mut self) {
        self.since = None;
        self.page = match self.page {
            Page::Changes => Page::Before,
            Page::Before => Page::After,
            Page::After => Page::Changes,
        };
    }
}

// Keep a selected target by session ID as the live list moves. Never replay
// a click at its old coordinates after a refresh.
fn session_targets(frame: &Frame) -> impl Iterator<Item = &str> {
    frame.rows.iter().filter_map(|r| {
        if r.which != Which::Sessions || r.form != Form::Row || r.more {
            return None;
        }
        let id = r.tap.as_ref()?.0.strip_prefix("open ")?;
        (id == r.key).then_some(id)
    })
}

fn change_at<'a>(changes: &'a [Change], item: &Change) -> Option<&'a Change> {
    changes
        .iter()
        .find(|other| other.session == item.session && other.row == item.row)
}

fn value(text: &str) -> &str {
    if text.trim().is_empty() {
        "space"
    } else {
        text.trim()
    }
}

fn changes(home: &Home, from: &Report, to: &Report, width: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    let removed = from
        .changes
        .iter()
        .filter(|old| change_at(&to.changes, old).is_none());
    for item in to.changes.iter().chain(removed) {
        let old = change_at(&from.changes, item).map_or(&item.before, |x| &x.after);
        let new = change_at(&to.changes, item).map_or(&item.before, |x| &x.after);
        if old == new {
            continue;
        }
        let difference = format!("{} → {}", value(old), value(new));
        let title = home
            .session(&item.session)
            .map_or("Session", |s| s.title.as_str());
        let room = width.saturating_sub(difference.width() + 2);
        let line = Line::new(
            "layout.change",
            vec![Piece::new(Tone::Title, cut(title, room))],
        )
        .right(vec![Piece::new(Tone::Changed, difference)]);
        lines.push(line);
    }
    lines
}

fn text(tone: Tone, words: impl Into<String>) -> Line {
    Line::new("layout", vec![Piece::new(tone, words)])
}

impl Review {
    fn summary(
        &mut self,
        home: &Home,
        from: (Style, bool),
        current: &Report,
        proposed: &Report,
        size: (u16, u16),
        ready: bool,
    ) -> Frame {
        let (cols, rows) = size;
        let width = usize::from(Margins::of(cols).width);
        let safe = current.safe && proposed.safe;
        self.can_apply = ready && safe && self.selected() != from && rows >= 10 && cols >= 36;
        let choices = CHOICES
            .iter()
            .enumerate()
            .map(|(i, choice)| {
                let tone = if *choice == self.choice {
                    Tone::On
                } else {
                    Tone::Text
                };
                let label = if cols >= 46 {
                    choice.label()
                } else {
                    ["Default", "Checks", "PR"][i]
                };
                Piece::tap(tone, format!(" {} {label} ", i + 1), choice.name())
            })
            .collect();
        let current_name = from.0.label();
        let current_mode = if from.1 { " · keep model" } else { "" };
        let action = if !safe {
            "Blocked. An action would change."
        } else if !ready {
            "Waiting for the session list."
        } else if self.selected() == from {
            "This layout is in use."
        } else if !self.can_apply {
            "Enlarge to apply."
        } else {
            "Keys, taps, and answers unchanged."
        };
        let mut head = vec![
            Line::heading("layout.title", "Session rows"),
            text(Tone::Dim, format!("In use   {current_name}{current_mode}")),
            Line::new("layout.options", choices),
            text(if safe { Tone::Good } else { Tone::Caution }, action),
        ];
        let mut board = Vec::new();
        let detail = match self.choice {
            Style::Default => "Restore the usual session details.",
            Style::Checks => "Passed / total while checks run.",
            Style::Pull => "Show the pull request number.",
        };
        board.push(text(Tone::Text, detail));
        if self.choice != Style::Default {
            let mode = if self.keep_model { "On" } else { "Off" };
            head.insert(
                3,
                Line::new(
                    "layout.model",
                    vec![Piece::tap(
                        Tone::Title,
                        format!(" M Keep model   {mode} "),
                        "model",
                    )],
                ),
            );
            let status = if proposed.eligible == 0 {
                "No matching PR on these rows.".to_owned()
            } else {
                format!("{} shown · {} won’t fit", proposed.visible, proposed.hidden)
            };
            board.push(text(Tone::Dim, status));
            if proposed.replaced > 0 {
                board.push(text(
                    Tone::Caution,
                    format!(
                        "Model hidden on {} {}",
                        proposed.replaced,
                        if proposed.replaced == 1 {
                            "row"
                        } else {
                            "rows"
                        }
                    ),
                ));
            }
        }
        let diff = changes(home, current, proposed, width);
        if diff.is_empty() {
            let hint = match self.choice {
                Style::Checks if self.keep_model => "Example   space → 2/7",
                Style::Checks => "Example   Opus → 2/7",
                Style::Pull => "Example   space → #418",
                Style::Default => "No visible changes.",
            };
            board.push(text(Tone::Dim, hint));
        } else {
            board.push(Line::blank());
            board.push(text(Tone::Name, "Before → After"));
            board.extend(diff);
        }
        if rows > 15 {
            board.push(Line::blank());
            board.push(text(Tone::Dim, "← → choose   ↑ ↓ scroll"));
            board.push(text(Tone::Dim, "Tab cycles before and after."));
            board.push(text(Tone::Dim, "Tap a title or use ↑ ↓ in a view."));
        }
        if rows < 8 {
            head.truncate(1);
        }
        let mut frame = Stack {
            head,
            board,
            open: true,
            ..Stack::default()
        }
        .place(cols, rows.saturating_sub(1), &mut self.scroll);
        let mut buttons = vec![Piece::tap(Tone::Text, " Esc cancel ", "cancel")];
        if cols >= 36 {
            buttons.push(Piece::tap(Tone::Text, " Tab view ", "compare"));
        }
        if self.can_apply {
            buttons.push(Piece::tap(Tone::On, " Enter apply ", "apply"));
        }
        footer(&mut frame, rows, buttons);
        frame
    }
}

fn footer(frame: &mut Frame, rows: u16, pieces: Vec<Piece>) {
    if rows == 0 {
        return;
    }
    let y = rows - 1;
    frame.rows.retain(|r| r.y < y && r.key != super::tabs::KEY);
    let line = Line {
        form: Form::Foot,
        ..Line::new("layout.foot", pieces)
    };
    frame.foot(
        Region::Main,
        Margins::of(frame.cols),
        y,
        (Which::Prompt, line),
    );
}

impl Screen {
    pub(crate) fn load_layout(&mut self, style: Style, keep_model: bool) {
        self.layout.style = style;
        self.layout.keep_model = keep_model;
    }

    pub(crate) fn take_layout(&mut self) -> Option<(Style, bool)> {
        let choice = self.layout.write.take()?;
        self.layout.saving = true;
        Some(choice)
    }

    pub(crate) fn layout_stored(&mut self, saved: bool) {
        self.layout.saving = false;
        self.stale = true;
        if !saved {
            self.say("Layout changed here only. Couldn’t save it.".into(), None);
        }
    }

    pub(super) fn reviewing(&self) -> bool {
        self.layout.review.is_some()
    }

    pub(super) fn preview_shown(&mut self, ms: u64) {
        if let Some(review) = &mut self.layout.review {
            review.since.get_or_insert(ms);
        }
    }

    pub(super) fn render_layout(&mut self, last: &Frame) {
        let style = self.layout.style;
        let Some(review) = &mut self.layout.review else {
            if style != Style::Default {
                fit(&mut self.frame, &self.home, style, self.layout.keep_model);
            }
            return;
        };
        let mut before = self.frame.clone();
        let mut current = fit(&mut before, &self.home, style, self.layout.keep_model);
        current.safe &= same_behavior(&self.frame, &before);
        let mut after = self.frame.clone();
        let mut proposed = fit(&mut after, &self.home, review.choice, review.keep_model);
        proposed.safe &= same_behavior(&self.frame, &after);
        let ready = self.known && self.away.is_none() && !self.missed && self.held.is_empty();
        if !current.safe || !proposed.safe {
            review.page = Page::Changes;
        }
        self.frame = if review.page == Page::Changes {
            review.summary(
                &self.home,
                (style, self.layout.keep_model),
                &current,
                &proposed,
                (self.cols, self.rows),
                ready,
            )
        } else {
            let (mut view, name) = if review.page == Page::Before {
                (before, "Before")
            } else {
                (after, "After")
            };
            let wide = self.cols >= 58;
            let (next, back) = if wide {
                (" Tab next ", " Esc back ")
            } else {
                (" Tab ", " Esc ")
            };
            let mut controls = vec![
                Piece::new(Tone::Changed, format!("{name}  ")),
                Piece::tap(Tone::Text, next, "compare"),
                Piece::tap(Tone::Text, back, "cancel"),
            ];
            let visible = review
                .inspected
                .as_deref()
                .filter(|id| session_targets(&view).any(|item| item == *id))
                .and_then(|id| self.home.session(id));
            let detail = match visible {
                Some(session) => format!(" Target · {}", session.title),
                None => {
                    review.inspected = None;
                    " Tap a title or ↑ ↓".to_owned()
                }
            };
            controls.push(Piece::new(Tone::Title, detail));
            footer(&mut view, self.rows, controls);
            view
        };
        if *last != self.frame {
            review.since = None;
        }
    }

    pub(super) fn reset_layout_targets(&mut self) {
        self.targets = Targets::default();
        self.shown_at = None;
        self.before = None;
        self.by_daemon = true;
        self.stale = true;
    }

    pub(super) fn layout_input(&mut self, input: &Input, arrived: u64) -> bool {
        let shortcut = matches!(input,Input::Key(k) if k.ctrl && !k.alt && k.code==Code::Char('o'));
        if !self.reviewing() {
            if !shortcut {
                return false;
            }
            if self.is_busy()
                || self.paste_notice.is_some()
                || self.layout.saving
                || self.layout.write.is_some()
            {
                return true;
            }
            let choice = if self.layout.style == Style::Default {
                Style::Checks
            } else {
                Style::Default
            };
            self.layout.review = Some(Review {
                choice,
                keep_model: self.layout.keep_model,
                ..Review::default()
            });
            self.reset_layout_targets();
            return true;
        }
        if matches!(input, Input::Focus(_)) {
            return false;
        }
        let Some(review) = &mut self.layout.review else {
            return false;
        };
        let shown = review
            .since
            .is_some_and(|at| arrived.saturating_sub(at) >= HOLD);
        let plain = match input {
            Input::Key(k) if *k == Key::plain(k.code) => Some(k.code),
            _ => None,
        };
        let tap = if let Input::Tap { col, row } = input
            && shown
        {
            self.frame
                .rows
                .iter()
                .filter(|r| r.y == *row && r.key.starts_with("layout."))
                .flat_map(|r| &r.spots)
                .find(|s| *col >= s.x && *col < s.x.saturating_add(s.width))
                .and_then(|s| s.tap.as_ref())
                .map(|t| t.0.as_str())
        } else {
            None
        };
        let back = plain == Some(Code::Esc) || tap == Some("cancel");
        let ok = plain == Some(Code::Enter) || tap == Some("apply");
        let compare = plain == Some(Code::Tab) || tap == Some("compare");
        let cancel = shortcut || matches!(input,Input::Key(k) if k.ctrl && k.code==Code::Char('c'));
        let mut close = cancel;
        if back && review.page != Page::Changes {
            review.page = Page::Changes;
            review.since = None;
        } else if back {
            close = true;
        } else if compare {
            review.compare();
        } else if review.page != Page::Changes {
            if let Input::Tap { col, row } = input
                && shown
            {
                review.inspected = tap_session(&self.frame, *col, *row);
            } else if matches!(plain, Some(Code::Up | Code::Down)) {
                review.inspect_next(&self.frame, plain == Some(Code::Up));
            }
        } else if ok
            && shown
            && review.can_apply
            && !self.missed
            && self.held.is_empty()
            && self.away.is_none()
        {
            (self.layout.style, self.layout.keep_model) = review.selected();
            self.layout.write = Some(review.selected());
            close = true;
        } else if review.choice != Style::Default
            && (matches!(plain, Some(Code::Char('m' | 'M'))) || tap == Some("model"))
        {
            review.keep_model = !review.keep_model;
            review.select(review.choice);
        } else if let Some(choice) = tap.and_then(Style::named) {
            review.select(choice);
        } else {
            match plain {
                Some(Code::Char(c @ '1'..='3')) => {
                    review.select(CHOICES[(c as u8 - b'1') as usize])
                }
                Some(Code::Left) => review.step(-1),
                Some(Code::Right) => review.step(1),
                Some(Code::Up) => review.scroll.offset = review.scroll.offset.saturating_sub(1),
                Some(Code::Down) => review.scroll.offset = review.scroll.offset.saturating_add(1),
                _ => {
                    if let Input::Wheel { by, .. } = input {
                        review.scroll.offset =
                            review.scroll.offset.saturating_add_signed(isize::from(*by));
                    }
                }
            }
        }
        if close {
            self.layout.review = None;
            self.reset_layout_targets();
            self.pressed = Some(arrived);
            self.prompt_returned = Some(Since::Pending);
        } else if !matches!(input, Input::Point { .. }) {
            self.stale = true;
        }
        true
    }
}

#[cfg(test)]
mod tests;
