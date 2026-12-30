// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The address stays fixed while the answer behind it may keep changing.

use super::*;
use crate::markdown::WebLink;
use crate::view::CellWidth;
use std::collections::HashSet;

#[derive(Default)]
enum Browser {
    #[default]
    Ready,
    Opening(u64),
    Opened,
    Failed,
}

#[derive(Default)]
pub(super) struct Links {
    addresses: Vec<WebLink>,
    at: usize,
    browser: Browser,
    stopped: bool,
}

impl Panel {
    pub(in crate::screen) fn paste_stopped(&self) -> bool {
        self.links.as_ref().is_some_and(|links| links.stopped)
    }
}

impl Links {
    pub(super) fn heading(&self) -> Piece {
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

    pub(super) fn content(&self, width: usize) -> Vec<Line> {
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
            paragraph(&mut lines, "address", Tone::Text, address, width);
        }
        if self.stopped {
            paragraph(
                &mut lines,
                "stopped",
                Tone::Caution,
                "Paste stopped. Esc goes back.",
                width,
            );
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
            Browser::Failed => paragraph(
                &mut lines,
                "failed",
                Tone::Caution,
                "Couldn’t open the browser.",
                width,
            ),
        }
        lines.push(action("link.copy", "Copy link", "Ctrl+C"));
        lines
    }
}

impl Screen {
    pub(super) fn preview_link(&mut self, input: &Input, arrived: u64) -> bool {
        let (frame, targets) = self.seen(arrived);
        let tapped = match input {
            Input::Key(key)
                if self.replies.open()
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
        if self.is_busy() || self.paste_notice.is_some() || self.help.is_some() || self.reviewing()
        {
            return true;
        }
        // Tab visits each address once, even when a long caption spans several rows.
        let mut links = Links::default();
        if self.replies.open() {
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
            self.panel = Some(Panel {
                links: Some(links),
                ..Panel::default()
            });
            self.reset_layout_targets();
        }
        true
    }

    pub(super) fn link_input(&mut self, input: &Input, arrived: u64) -> bool {
        let command = match input {
            Input::Key(k) if *k == Key::plain(Code::Enter) => "link.open",
            Input::Key(k)
                if k.code == Code::Copy || k.ctrl && !k.alt && k.code == Code::Char('c') =>
            {
                "link.copy"
            }
            Input::Key(k) if k.code == Code::Tab && k.shift => "link.prev",
            Input::Key(k) if k.code == Code::Tab => "link.next",
            Input::PasteStopped(_) | Input::Paste(_) | Input::PasteEnd => {
                if let Some(links) = self.panel.as_mut().and_then(|p| p.links.as_mut()) {
                    links.stopped = matches!(input, Input::PasteStopped(_));
                }
                self.reset_layout_targets();
                return true;
            }
            _ => return false,
        };
        self.link_command(command, arrived);
        true
    }

    pub(super) fn link_command(&mut self, command: &str, arrived: u64) {
        let Some(panel) = &mut self.panel else { return };
        let Some(links) = &mut panel.links else {
            return;
        };
        if links.stopped {
            return;
        }
        let count = links.addresses.len();
        if matches!(command, "link.next" | "link.prev") && count > 1 {
            let step = if command == "link.next" { 1 } else { count - 1 };
            links.at = (links.at + step) % count;
            links.browser = Browser::Ready;
            panel.top = 0;
            panel.selected.clear();
            self.reset_layout_targets();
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
            "link.open" if matches!(links.browser, Browser::Ready) => {
                self.asked_so_far += 1;
                links.browser = Browser::Opening(self.asked_so_far);
                self.effects
                    .push(Effect::OpenLink(self.asked_so_far, address.clone()));
            }
            "link.copy" => {
                let text = address.as_str().to_owned();
                self.selection.copies(crate::cursor::Cut::quote(text));
            }
            _ => {}
        }
    }

    pub(crate) fn link_opened(&mut self, id: u64, ok: bool) {
        if let Some(links) = self.panel.as_mut().and_then(|p| p.links.as_mut())
            && matches!(links.browser, Browser::Opening(n) if n == id)
        {
            links.browser = if ok { Browser::Opened } else { Browser::Failed };
            self.stale = true;
        }
    }
}
