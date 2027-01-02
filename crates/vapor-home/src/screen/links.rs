// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The address stays fixed while the answer behind it may keep changing.

use super::*;
use crate::markdown::WebLink;
use crate::view::{CellWidth, Tap};
use std::collections::HashSet;

use vapor_core::browser::Browser;

#[derive(Default)]
pub(super) struct Links {
    addresses: Vec<WebLink>,
    at: usize,
    browser: Browser,
    pub(super) stopped: bool,
    top: usize,
    total: usize,
}

fn line(key: &str, tone: Tone, text: impl Into<String>) -> Line {
    Line::new(key, vec![Piece::new(tone, text)])
}

impl Links {
    fn scroll(&mut self, by: isize, room: usize) {
        self.top = self
            .top
            .saturating_add_signed(by)
            .min(self.total.saturating_sub(room));
    }

    fn heading(&self) -> Piece {
        let count = self.addresses.len();
        if count == 1 {
            Piece::new(Tone::Dim, "Web link")
        } else {
            Piece::tap(
                Tone::Changed,
                format!("{} of {count}  Tab ›", self.at + 1),
                "link.next",
            )
        }
    }

    fn content(&self, width: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        let address = self.addresses[self.at].as_str();
        // If the path fits on its own line, don't leave the last digit of
        // a pull request by itself. Both rows still copy as a single word.
        if address.width() > width
            && let Some((_, rest)) = address.split_once("://")
            && let Some((host, path)) = rest.split_once('/')
            && !host.contains(['?', '#'])
            && address.len() - path.len() <= width
            && path.width() <= width
        {
            let origin = &address[..address.len() - path.len()];
            lines.push(line("address/0", Tone::Text, origin));
            lines.push(line("address/1", Tone::Text, path).joined(Join::Word));
        } else {
            lines.extend(Line::flow("address", Tone::Text, address, width.max(2)));
        }
        if self.stopped {
            lines.extend(Line::flow(
                "stopped",
                Tone::Caution,
                "Paste stopped. Esc goes back.",
                width,
            ));
            return lines;
        }
        if width < "Open link".len() {
            return lines;
        }
        let action = |name, label: &str, key: &str| {
            let mut row = Line::new(name, vec![Piece::tap(Tone::Changed, label, name)]);
            row.right.push(Piece::tap(Tone::Dim, key, name));
            row
        };
        match self.browser {
            Browser::Ready => lines.push(action("link.open", "Open link", "Enter")),
            Browser::Opening(_) => lines.push(line("opening", Tone::Dim, "Opening…")),
            Browser::Opened => lines.push(line("opened", Tone::Dim, "Opened in browser")),
            Browser::Failed => lines.extend(Line::flow(
                "failed",
                Tone::Caution,
                "Couldn’t open the browser.",
                width,
            )),
        }
        lines.push(action("link.copy", "Copy link", "Ctrl+C"));
        lines
    }
}

impl Screen {
    fn preview_link(&mut self, input: &Input, arrived: u64) -> bool {
        let (frame, targets) = self.seen(arrived);
        let tapped = match input {
            Input::Key(key)
                if (self.replies.open() || self.inbox.is_some())
                    && key.ctrl
                    && !key.alt
                    && !key.shift
                    && key.code == Code::Char('p') =>
            {
                None
            }
            Input::Tap { col, row } => {
                let Some(hit) = targets::hit(frame, *col, *row) else {
                    return false;
                };
                let list = hit.tap.0 == "reader.links" && self.replies.open();
                if !list && !WebLink::is_tap(&hit.tap) {
                    return false;
                }
                if !targets.settled(hit.row, arrived) || !self.is_as_seen((*col, *row), arrived) {
                    return true;
                }
                if list {
                    None
                } else {
                    let Some(link) = WebLink::from_tap(&hit.tap) else {
                        return true;
                    };
                    Some(link)
                }
            }
            _ => return false,
        };
        if self.is_busy()
            || self.paste_notice.is_some()
            || self.paste_stopped()
            || self.help.is_some()
        {
            return true;
        }
        // Tab visits each address once, even when a long caption spans several rows.
        let mut links = Links::default();
        if self.replies.open() || self.inbox.is_some() {
            let mut seen = HashSet::new();
            links.addresses = frame
                .rows
                .iter()
                .filter(|row| row.which == Which::Sessions && row.key == "content")
                .flat_map(|row| &row.spots)
                .filter(|spot| spot.width > 0)
                .filter_map(|spot| spot.tap.as_ref())
                .filter(|tap| seen.insert(*tap))
                .filter_map(WebLink::from_tap)
                .collect();
        }
        if let Some(link) = tapped {
            if let Some(index) = links.addresses.iter().position(|addr| addr == &link) {
                links.at = index;
            } else {
                links.addresses = vec![link];
            }
        }
        if !links.addresses.is_empty() {
            self.idle.cancel();
            self.links = Some(links);
            self.reset_link_targets();
        }
        true
    }

    pub(super) fn reset_link_targets(&mut self) {
        self.targets = Targets::default();
        self.shown_at = None;
        self.before = None;
        self.by_daemon = true;
        self.stale = true;
    }

    fn link_room(&self) -> usize {
        usize::from(self.rows.saturating_sub(2)).max(1)
    }

    pub(super) fn link_frame(&mut self) -> Frame {
        let room = self.link_room();
        let links = self.links.as_mut().expect("link preview open");
        let mut frame = Frame::empty(self.cols);
        if self.rows == 0 || self.cols < 4 {
            return frame;
        }
        let m = Margins::of(self.cols);
        let mut place = |y, line| frame.foot(Region::Main, m, y, (Which::Usage, line));
        let mut head = line("back", Tone::Title, "‹ Back");
        head.tap = Some(Tap("back".into()));
        head.right.push(links.heading());
        place(0, head);
        if self.rows < 3 {
            return frame;
        }
        let mut lines = links.content(m.width.into());
        let total = lines.len();
        links.total = total;
        links.top = links.top.min(total.saturating_sub(room));
        let top = links.top;
        let shown = top..total.min(top + room);
        let ends = layout::beyond(&shown, total, |nth| Line {
            nth: Some(nth),
            ..lines[nth].clone()
        });
        layout::complete(lines.get_mut(shown).into_iter().flatten(), ends);
        // Space the actions apart while keeping each address together.
        let spaced = total + lines.iter().filter(|l| l.join == Join::Line).count() <= room;
        let mut gap = 0;
        for (i, mut row) in lines.into_iter().enumerate().skip(top).take(room) {
            row.nth = Some(i);
            if spaced && row.join == Join::Line {
                gap += 1;
            }
            place((i - top + 1) as u16 + gap, row);
        }
        let copied = self.selection.note();
        if total <= room {
            if let Some(copied) = copied {
                place(self.rows - 1, line("copied", Tone::Dim, copied));
            }
            return frame;
        }
        let tone = copied.as_ref().map_or(Tone::Dim, |_| Tone::Text);
        let note = if let Some(copied) = copied {
            copied
        } else if self.away.is_some() || self.missed {
            "Offline".into()
        } else if let Some((_, count)) = self.queue_count() {
            count
        } else {
            format!("{}/{}", top + 1, total)
        };
        let mut foot = Line::new(
            "pages",
            vec![
                Piece::tap(
                    Tone::Title,
                    if m.width < 28 { "↑ Up" } else { "↑ Prev" },
                    "prev",
                ),
                Piece::new(tone, format!("  {note}")),
            ],
        );
        foot.right.push(Piece::tap(Tone::Title, "Next ↓", "next"));
        place(self.rows - 1, foot);
        frame
    }

    pub(super) fn link_input(&mut self, input: &Input, arrived: u64) -> bool {
        let room = self.link_room();
        let Some(links) = &mut self.links else {
            return self.preview_link(input, arrived);
        };
        let action = match input {
            Input::Key(k) if *k == Key::plain(Code::Enter) => "link.open",
            Input::Key(k)
                if k.code == Code::Copy || k.ctrl && !k.alt && k.code == Code::Char('c') =>
            {
                "link.copy"
            }
            Input::Key(k) if k.code == Code::Tab && k.shift => "link.prev",
            Input::Key(k) => match k.code {
                Code::Tab => "link.next",
                Code::Esc => "back",
                Code::PageUp => "prev",
                Code::PageDown => "next",
                Code::Up => "up",
                Code::Down => "down",
                Code::Home => "home",
                Code::End => "end",
                _ => return true,
            },
            Input::Tap { col, row } => {
                let Some(hit) = targets::hit(&self.frame, *col, *row).filter(|hit| {
                    self.shown_at.is_some_and(|at| at <= arrived)
                        && self.targets.settled(hit.row, arrived)
                }) else {
                    return true;
                };
                self.link_command(&hit.tap.0, arrived);
                return true;
            }
            Input::Wheel { by, .. } => {
                links.scroll(isize::from(*by), room);
                return true;
            }
            Input::PasteStopped(_) | Input::Paste(_) | Input::PasteEnd => {
                links.stopped = matches!(input, Input::PasteStopped(_));
                self.reset_link_targets();
                return true;
            }
            _ => return true,
        };
        self.link_command(action, arrived);
        true
    }

    fn link_command(&mut self, command: &str, arrived: u64) {
        let room = self.link_room();
        let Some(links) = &mut self.links else { return };
        match command {
            "back" => {
                self.links = None;
                self.reset_link_targets();
                // Enter can arrive before the restored draft has been drawn.
                self.pressed = Some(arrived);
                self.prompt_returned = Some(Since::Pending);
                self.replies.restored();
                return;
            }
            "prev" => return links.scroll(-(room as isize), room),
            "next" => return links.scroll(room as isize, room),
            "up" => return links.scroll(-1, room),
            "down" => return links.scroll(1, room),
            "home" => return links.scroll(isize::MIN, room),
            "end" => return links.scroll(isize::MAX, room),
            _ => {}
        }
        if links.stopped {
            return;
        }
        let count = links.addresses.len();
        if matches!(command, "link.next" | "link.prev") && count > 1 {
            let step = if command == "link.next" { 1 } else { count - 1 };
            links.at = (links.at + step) % count;
            links.browser = Browser::Ready;
            links.top = 0;
            self.reset_link_targets();
            return;
        }
        // A key may have been on its way before the person saw the address.
        if self.shown_at.is_none_or(|at| arrived < at)
            || !self.frame.rows.iter().enumerate().any(|(i, row)| {
                row.spots
                    .iter()
                    .any(|s| s.tap.as_ref().is_some_and(|tap| tap.0 == command))
                    && self.targets.settled(i, arrived)
            })
        {
            return;
        }
        let address = &links.addresses[links.at];
        match command {
            "link.open" => {
                let Some(id) = self.asked_so_far.checked_add(1) else {
                    return;
                };
                if links.browser.begin(id) {
                    self.asked_so_far = id;
                    self.effects.push(Effect::OpenLink(id, address.clone()));
                }
            }
            "link.copy" => {
                let text = address.as_str().to_owned();
                self.selection.copies(crate::cursor::Cut::quote(text));
            }
            _ => {}
        }
    }

    pub(crate) fn link_opened(&mut self, id: u64, ok: bool) {
        if let Some(links) = self.links.as_mut()
            && links.browser.finish(id, ok)
        {
            self.stale = true;
        }
        #[cfg(feature = "desktop")]
        if let Some((_, browser)) = &mut self.desktop_browser
            && browser.finish(id, ok)
        {
            self.stale = true;
        }
    }
}
