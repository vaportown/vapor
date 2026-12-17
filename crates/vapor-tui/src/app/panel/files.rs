// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The tab carries an opaque File ID. Only the local Files service can
//! resolve it. Never accept an on-disk path or an opener from the tab.

use super::{Control, Shared, TuiState};
use crate::{
    app::original::{Preview, Reading},
    document::Document,
    forum_panel::clean,
    graphics::Overlay,
    ui::color,
};
use crossterm::event::KeyCode as Key;
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use std::{cell::RefCell, sync::Arc};
use vapor_proto::surface;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Preview,
    Save,
    Open,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Music(super::music::Request),
    List { after: Option<String> },
    Read { id: String, action: Action },
}

pub enum Answer {
    Music(super::music::Track),
    List {
        rows: Vec<(String, String)>,
        next: Option<String>,
    },
    File {
        id: String,
        name: String,
        bytes: u64,
        text: Option<String>,
        png: Option<Preview>,
        can_open: bool,
    },
    Copied {
        id: String,
        notice: String,
    },
}

#[derive(Clone, Default)]
pub(super) struct Files {
    rows: Vec<(String, String)>,
    next: Option<String>,
    cursors: Vec<String>,
    selected: usize,
    list: super::PanelList,
    current: Option<String>,
    returning: Option<String>,
    title: String,
    text: Option<Arc<Document>>,
    image: Option<Arc<Preview>>,
    reading: RefCell<Reading>,
    loaded: bool,
    failed: bool,
    can_open: bool,
    notice: Option<String>,
}

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files").finish_non_exhaustive()
    }
}

impl Shared {
    pub(super) fn request_file(&mut self, req: Request) {
        if self.changing_tabs() {
            return;
        }
        self.pending = None;
        self.error = None;
        if let Request::Read {
            id,
            action: Action::Preview,
        } = &req
        {
            self.files = Files {
                current: Some(id.clone()),
                cursors: std::mem::take(&mut self.files.cursors),
                selected: self
                    .files
                    .rows
                    .iter()
                    .position(|(row, _)| row == id)
                    .unwrap_or(self.files.selected),
                list: std::mem::take(&mut self.files.list),
                ..Default::default()
            };
        } else if matches!(req, Request::List { .. }) {
            self.files = Files {
                cursors: std::mem::take(&mut self.files.cursors),
                selected: self.files.selected,
                returning: self.files.current.take(),
                list: std::mem::take(&mut self.files.list),
                ..Default::default()
            };
        } else {
            self.files.notice = Some("Preparing copy…".into());
        }
        self.next = Some(super::Request::Files(req));
    }

    pub(super) fn file_key(&mut self, key: Key, wheel: bool) -> bool {
        if self.changing_tabs() {
            return false;
        }
        if self.files.failed && key == Key::Char('r') {
            self.show(self.selected);
            return true;
        }
        let files = &mut self.files;
        if let Some(id) = files.current.clone() {
            match key {
                Key::Esc => {
                    let after = files.cursors.last().cloned();
                    self.request_file(Request::List { after });
                }
                Key::Char('s' | 'o')
                    if files.loaded && (key == Key::Char('s') || files.can_open) =>
                {
                    if !matches!(self.pending.as_deref(), Some(super::Request::Files(_)))
                        && !matches!(self.next, Some(super::Request::Files(_)))
                    {
                        self.request_file(Request::Read {
                            id,
                            action: if key == Key::Char('o') {
                                Action::Open
                            } else {
                                Action::Save
                            },
                        });
                    }
                }
                _ => return files.reading.borrow_mut().key(key),
            }
        } else {
            if !files.loaded {
                return matches!(
                    key,
                    Key::Enter
                        | Key::Up
                        | Key::Down
                        | Key::PageUp
                        | Key::PageDown
                        | Key::Home
                        | Key::End
                );
            }
            let edge = files
                .list
                .at_edge(key, wheel, files.selected, files.rows.len());
            match key {
                Key::Enter => {
                    if let Some((id, _)) = files.rows.get(files.selected) {
                        let id = id.clone();
                        self.request_file(Request::Read {
                            id,
                            action: Action::Preview,
                        });
                    }
                }
                Key::PageDown | Key::Down if edge && files.next.is_some() => {
                    let Some(next) = files.next.take() else {
                        return true;
                    };
                    files.cursors.push(next.clone());
                    files.selected = 0;
                    self.request_file(Request::List { after: Some(next) });
                }
                Key::PageUp | Key::Up if edge && !files.cursors.is_empty() => {
                    files.cursors.pop();
                    files.selected = usize::MAX;
                    let after = files.cursors.last().cloned();
                    self.request_file(Request::List { after });
                }
                Key::Home if !files.cursors.is_empty() => {
                    files.cursors.clear();
                    files.selected = 0;
                    self.request_file(Request::List { after: None });
                }
                _ => {
                    let Some(to) =
                        files
                            .list
                            .navigate(key, wheel, files.selected, files.rows.len())
                    else {
                        return false;
                    };
                    files.selected = to;
                }
            }
        }
        true
    }
}

impl Files {
    pub(super) fn showing(&self, id: &str) -> bool {
        self.loaded && self.current.is_none() && self.rows.iter().any(|(row, _)| row == id)
    }

    pub(super) fn receive(&mut self, req: &Request, answer: Answer) -> bool {
        match (req, answer) {
            (Request::List { .. }, Answer::List { rows, next }) => {
                // A refreshed page can reorder files while a preview is open.
                // If the file disappeared, keep the nearest remaining row.
                self.selected = self
                    .returning
                    .take()
                    .and_then(|id| rows.iter().position(|(row, _)| *row == id))
                    .unwrap_or_else(|| self.selected.min(rows.len().saturating_sub(1)));
                self.rows = rows;
                self.next = next.filter(|cursor| !self.cursors.contains(cursor));
                self.list.visible.set(0);
            }
            (
                Request::Read {
                    id: asked,
                    action: Action::Preview,
                },
                Answer::File {
                    id,
                    name,
                    bytes,
                    text,
                    png,
                    can_open,
                },
            ) if id == *asked => {
                self.title = format!("{} · {} B", clean(&name, false), bytes);
                self.can_open = can_open;
                self.text = text.as_deref().map(|s| Arc::new(Document::read(s)));
                self.image = png.map(Arc::new);
            }
            (
                Request::Read {
                    id: asked,
                    action: Action::Save | Action::Open,
                },
                Answer::Copied { id, notice },
            ) if id == *asked => {
                self.notice = Some(clean(&notice, false));
            }
            _ => return false,
        }
        self.loaded = true;
        true
    }

    pub(super) fn unavailable() -> Self {
        Self {
            failed: true,
            ..Self::default()
        }
    }

    pub(super) fn draw(&self, state: &TuiState, frame: &mut Frame, mut body: Rect) {
        let muted = Style::new().fg(color(surface::MUTED));
        let accent = Style::new().fg(color(surface::ACCENT));
        if self.failed {
            state.panel_item(
                frame,
                body,
                Control::RetryFile,
                state.panel_hint("File unavailable · r refresh", "File unavailable · Refresh"),
                false,
            );
            return;
        }
        if !self.loaded {
            frame.render_widget(Line::styled("Opening Files…", muted), body);
            return;
        }
        if self.current.is_none() {
            let paged = self.next.is_some() || !self.cursors.is_empty();
            if paged && body.height > 1 {
                body.height -= 1;
                frame.render_widget(
                    Line::styled(
                        match (self.next.is_some(), self.cursors.is_empty()) {
                            _ if !state.panel_shortcuts() => "More pages",
                            (true, false) => "PgUp previous · PgDn more",
                            (true, true) => "PgDn more · Home first",
                            _ => "PgUp previous · Home first",
                        },
                        muted,
                    ),
                    Rect::new(body.x, body.bottom(), body.width, 1),
                );
            }
            let count = usize::from(body.height);
            let start = self.list.reveal(self.selected, self.rows.len(), count);
            if self.rows.is_empty() {
                let label = if paged {
                    "No files on this page"
                } else {
                    "No saved files"
                };
                frame.render_widget(Line::styled(label, muted), body);
                return;
            }
            for (i, (id, name)) in self.rows.iter().enumerate().skip(start).take(count) {
                let row = Rect::new(body.x, body.y + (i - start) as u16, body.width, 1);
                state.panel_item(
                    frame,
                    row,
                    Control::File(id.clone()),
                    &clean(name, false),
                    i == self.selected,
                );
            }
            return;
        }
        frame.render_widget(Line::styled(self.title.as_str(), accent), body);
        if body.height < 2 {
            return;
        }
        body.y += 1;
        body.height -= 2;
        let y = body.bottom();
        if let Some(notice) = &self.notice {
            frame.render_widget(
                Line::styled(notice.as_str(), muted),
                Rect::new(body.x, y, body.width, 1),
            );
        } else {
            state.panel_item(
                frame,
                Rect::new(body.x, y, body.width.min(12), 1),
                Control::SaveFile,
                state.panel_hint("s Save copy", "Save copy"),
                false,
            );
            if self.can_open && body.width >= 24 {
                state.panel_item(
                    frame,
                    Rect::new(body.x + 12, y, 11, 1),
                    Control::OpenFile,
                    state.panel_hint("o Open copy", "Open copy"),
                    false,
                );
            }
        }
        if body.is_empty() {
            return;
        }
        if let Some(text) = self.text.as_deref() {
            self.reading.borrow_mut().draw(frame, body, text);
        } else if let Some(Preview::Image { pixels, .. }) = self.image.as_deref() {
            let target = crate::canvas::fit(body, pixels.width(), pixels.height());
            crate::canvas::draw_pixels(frame, target, pixels, state.no_color);
            state.frame.borrow_mut().file = Some(target);
        } else {
            frame.render_widget(Line::styled("No inline preview", muted), body);
        }
    }
}

impl TuiState {
    pub(crate) fn file_overlay(&self, out: &mut Overlay) {
        if let Some(rect) = self.frame.borrow().file
            && self.owns_panel()
            && let Some(Preview::Image { image, .. }) = self.panel.files.image.as_deref()
        {
            out.place(image, rect);
        }
    }
}
