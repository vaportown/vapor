// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Body, Content, Kind, PAGE_SIZE, Page, Request, Response, Row};
use crate::{
    ExitSignals, GraphicsMode, TerminalGuard,
    app::original::{Preview, Reading},
    graphics::{self, Overlay},
    scroll::{self, ListOffset},
    ui::{self, color},
};
use crossterm::event::{self, Event, KeyCode as Key, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::Paragraph,
};
use std::{
    io::{self, Write},
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};
use vapor_proto::surface;

pub enum Action {
    Close,
    Send(Request),
    Draw,
    None,
}

#[derive(Default)]
struct Folder {
    id: String,
    name: String,
    cursors: Vec<String>,
    selection: Option<String>,
    first: ListOffset,
}

struct File {
    handle: String,
    name: String,
    content: Content,
    reading: Reading,
}

#[derive(Default)]
pub struct Viewer {
    stack: Vec<Folder>,
    page: Option<Page>,
    file: Option<File>,
    pending: Option<Request>,
    // A heartbeat and at most one foreground request can be in flight. Only
    // a check sent after focus returned can unmask the preview.
    checking: Option<(String, bool)>,
    opening_name: Option<String>,
    failed: bool,
    hidden: bool,
    returning: bool,
    visible: Rect,
    image: Option<Rect>,
    controls: Vec<(Rect, Key)>,
}

impl Viewer {
    fn invalidate(&mut self) {
        self.visible = Rect::default();
        self.image = None;
        self.controls.clear();
    }

    pub fn withdraw(&mut self) {
        *self = Self {
            failed: true,
            ..Self::default()
        };
    }

    fn request(&mut self, query: Request) -> Action {
        self.invalidate();
        self.file = None;
        self.page = None;
        self.pending = Some(query.clone());
        Action::Send(query)
    }

    pub fn open(&mut self) -> Action {
        if self.failed || self.pending.is_some() || !self.stack.is_empty() {
            return Action::None;
        }
        self.request(Request::Open)
    }

    fn list(&mut self) -> Action {
        let Some(folder) = self.stack.last() else {
            return Action::Close;
        };
        self.request(Request::List {
            handle: folder.id.clone(),
            after: folder.cursors.last().cloned(),
        })
    }

    pub fn check(&mut self) -> Action {
        if self.pending.is_some()
            || self.checking.is_some()
            || self.failed
            || (self.hidden && !self.returning)
        {
            return Action::None;
        }
        let handle = self
            .file
            .as_ref()
            .map(|f| &f.handle)
            .or_else(|| self.page.as_ref().map(|p| &p.handle));
        let Some(id) = handle else {
            return Action::None;
        };
        self.checking = Some((id.clone(), self.returning));
        Action::Send(Request::Check(id.clone()))
    }

    pub fn receive(&mut self, response: Response) {
        if self.accept(response).is_none() {
            self.withdraw();
        }
    }

    fn accept(&mut self, response: Response) -> Option<()> {
        if let Some((id, returning)) = self.checking.take() {
            if !matches!(response, Response::Current(handle) if handle == id) {
                return None;
            }
            if returning && std::mem::take(&mut self.returning) {
                self.hidden = false;
            }
            return Some(());
        }
        let pending = self.pending.take()?;
        let page = match (pending, response) {
            (Request::Preview(id), Response::Preview { handle, content }) if id == handle => {
                let folder = self.stack.last()?;
                if folder.selection.as_ref()? != &id {
                    return None;
                }
                self.file = Some(File {
                    handle,
                    name: self.opening_name.take()?,
                    content,
                    reading: Reading::default(),
                });
                return Some(());
            }
            (Request::Open, Response::Page(page))
                if self.stack.is_empty() && page.parent.is_none() =>
            {
                self.stack.push(Folder {
                    id: page.handle.clone(),
                    name: page.name.clone(),
                    ..Default::default()
                });
                page
            }
            (Request::List { handle, after }, Response::Page(page)) if handle == page.handle => {
                let folder = self.stack.last()?;
                let parent = self.stack.iter().rev().nth(1).map(|f| &f.id);
                if folder.id != handle
                    || folder.name != page.name
                    || after.as_ref() != folder.cursors.last()
                    || page.parent.as_ref() != parent
                {
                    return None;
                }
                page
            }
            _ => return None,
        };
        let folder = self.stack.last_mut()?;
        if page.entries.len() > PAGE_SIZE
            || page.next.as_ref().is_some_and(|next| {
                page.entries.len() != PAGE_SIZE
                    || page.entries.last().is_none_or(|r| r.handle != *next)
                    || folder.cursors.contains(next)
            })
            || page.entries.iter().enumerate().any(|(i, row)| {
                row.handle == page.handle
                    || page.entries[..i].iter().any(|r| r.handle == row.handle)
            })
        {
            return None;
        }
        if let Some(id) = &folder.selection {
            if !page.entries.iter().any(|r| &r.handle == id) {
                return None;
            }
        } else {
            folder.selection = page.entries.first().map(|r| r.handle.clone());
        }
        self.page = Some(page);
        Some(())
    }

    // spec[impl files.preview.directory]
    fn enter(&mut self, index: usize) -> Action {
        let Some(row) = self.page.as_ref().and_then(|p| p.entries.get(index)) else {
            return Action::None;
        };
        let id = row.handle.clone();
        let folder = self.stack.last_mut().expect("page has a folder");
        folder.selection = Some(id.clone());
        match &row.kind {
            Kind::Folder => {
                self.stack.push(Folder {
                    id,
                    name: row.name.clone(),
                    ..Default::default()
                });
                self.list()
            }
            Kind::File { .. } => {
                self.opening_name = Some(row.name.clone());
                self.request(Request::Preview(id))
            }
        }
    }

    fn key(&mut self, key: Key, wheel: bool) -> Action {
        if key == Key::Char('q')
            || key == Key::Esc
                && (self.failed
                    || self.pending.is_some() && self.page.is_none() && self.file.is_none())
        {
            return Action::Close;
        }
        if self.failed || self.hidden || self.pending.is_some() {
            return Action::None;
        }
        if key == Key::Esc {
            if self.file.is_none() {
                self.stack.pop();
            }
            return self.list();
        }
        if self.visible.is_empty() {
            return Action::None;
        }
        if let Some(file) = &mut self.file {
            return if file.reading.key(key) {
                Action::Draw
            } else {
                Action::None
            };
        }
        let Some((folder, page)) = self.stack.last_mut().zip(self.page.as_ref()) else {
            return Action::None;
        };
        let Some(selected) = selected(folder, page) else {
            return Action::None;
        };
        if key == Key::Enter {
            return self.enter(selected);
        }
        let count = page.entries.len();
        let height = usize::from(self.visible.height);
        let edge = folder.first.at_edge(key, wheel, selected, count, height);
        if edge
            && matches!(key, Key::PageDown | Key::Down | Key::Char('j'))
            && let Some(cursor) = &page.next
        {
            folder.cursors.push(cursor.clone());
            folder.selection = None;
            folder.first.set(0);
            return self.list();
        }
        if edge
            && matches!(key, Key::PageUp | Key::Up | Key::Char('k'))
            && let Some(cursor) = folder.cursors.pop()
        {
            folder.selection = Some(cursor);
            folder.first.set(usize::MAX);
            return self.list();
        }
        let Some(index) = scroll::position(key, selected, count - 1, height) else {
            return Action::None;
        };
        if wheel || scroll::page_key(key) {
            folder.first.step(key, count, height);
        }
        folder.selection = Some(page.entries[index].handle.clone());
        self.invalidate();
        Action::Draw
    }

    pub fn event(&mut self, event: Event) -> Action {
        match event {
            Event::Key(key) if scroll::navigable_event(key) => {
                if key.modifiers == KeyModifiers::CONTROL && key.code == Key::Char('c') {
                    return Action::Close;
                }
                if key.modifiers.is_empty() {
                    return self.key(key.code, false);
                }
            }
            Event::FocusLost => {
                self.hidden = true;
                self.returning = false;
                if let Some((_, returning)) = self.checking.as_mut() {
                    *returning = false;
                }
                self.invalidate();
                return Action::Draw;
            }
            Event::FocusGained => {
                self.hidden = true;
                self.returning = true;
                self.invalidate();
                let action = self.check();
                return if matches!(action, Action::None) {
                    Action::Draw
                } else {
                    action
                };
            }
            Event::Resize(..) => {
                self.invalidate();
                return Action::Draw;
            }
            Event::Mouse(mouse) if mouse.modifiers.is_empty() => {
                let point = (mouse.column, mouse.row).into();
                let left = mouse.kind == MouseEventKind::Down(MouseButton::Left);
                if left
                    && let Some((_, key)) =
                        self.controls.iter().find(|(area, _)| area.contains(point))
                {
                    return self.key(*key, false);
                }
                if !self.visible.contains(point) || self.pending.is_some() {
                    return Action::None;
                }
                if let Some(key) = scroll::wheel(mouse) {
                    return self.key(key, true);
                }
                if left
                    && self.page.is_some()
                    && let Some(folder) = self.stack.last()
                {
                    return self
                        .enter(folder.first.get() + usize::from(mouse.row - self.visible.y));
                }
            }
            _ => {}
        }
        Action::None
    }
}

fn selected(folder: &Folder, page: &Page) -> Option<usize> {
    let id = folder.selection.as_ref()?;
    page.entries.iter().position(|r| &r.handle == id)
}

impl Viewer {
    fn shortcuts(&self) -> Vec<(&'static str, Option<Key>)> {
        let mut hints = vec![("q Quit", Some(Key::Char('q')))];
        if self.hidden && !self.failed {
            return hints;
        }
        if self.failed || self.page.is_none() && self.file.is_none() {
            hints.push(("Esc Close", Some(Key::Esc)));
        } else if let Some(file) = &self.file {
            hints.push(("Esc Back", Some(Key::Esc)));
            if matches!(file.content.0, Body::Text(..)) {
                hints.push(("↑↓ Read", None));
            }
        } else if let Some((page, folder)) = self.page.as_ref().zip(self.stack.last()) {
            hints.push((
                if self.stack.len() > 1 {
                    "Esc Back"
                } else {
                    "Esc Close"
                },
                Some(Key::Esc),
            ));
            if !page.entries.is_empty() {
                hints.push(("Enter Open", Some(Key::Enter)));
                hints.push(("↑↓ Select", None));
                if !folder.cursors.is_empty() {
                    hints.push(("PgUp Back", Some(Key::PageUp)));
                }
                if page.next.is_some() {
                    hints.push(("PgDn More", Some(Key::PageDown)));
                }
            }
        }
        hints
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, no_color: bool) {
        self.invalidate();
        let area = frame.area();
        let hints = self.shortcuts();
        let labels: Vec<_> = hints.iter().map(|(label, _)| *label).collect();
        let lines = ui::shortcut_rows_with_targets(
            area.width,
            (area.height / 3).clamp(1, 3),
            &labels,
            |i, rect| {
                if let Some(key) = hints[i].1 {
                    self.controls.push((rect, key));
                }
            },
        );
        let [header, body, status, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(lines.len() as u16),
        ])
        .areas(area);
        for (rect, _) in &mut self.controls {
            rect.x += controls.x;
            rect.y += controls.y;
            *rect = rect.intersection(controls);
        }
        frame.render_widget(Paragraph::new(lines), controls);
        let accent = Style::new()
            .fg(color(surface::ACCENT))
            .add_modifier(Modifier::BOLD);
        let muted = Style::new().fg(color(surface::MUTED));
        let (title, description) = if self.failed {
            frame.render_widget(
                Paragraph::new("Select the folder again.\nRun vapor tui --directory"),
                body,
            );
            ("Folder unavailable".to_string(), "Visit ended".to_string())
        } else if self.hidden {
            ("Files".to_string(), "Preview hidden".to_string())
        } else if let Some(file) = &mut self.file {
            self.visible = body;
            let note = match &file.content.0 {
                Body::Text(doc, cut) => {
                    file.reading.draw(frame, body, doc);
                    if *cut {
                        "First 64 KiB · Read only"
                    } else {
                        "Read only"
                    }
                }
                Body::Image(preview) => {
                    if let Preview::Image { pixels, .. } = preview.as_ref() {
                        let target = crate::canvas::fit(body, pixels.width(), pixels.height());
                        crate::canvas::draw_pixels(frame, target, pixels, no_color);
                        self.image = Some(target);
                    }
                    "PNG · Read only"
                }
            };
            (file.name.clone(), note.into())
        } else if let Some((page, folder)) = self.page.as_ref().zip(self.stack.last()) {
            let count = page.entries.len();
            let index = selected(folder, page).unwrap_or(0);
            let start = folder.first.reveal(index, count, usize::from(body.height));
            let offset = folder.cursors.len() * PAGE_SIZE;
            self.visible = body;
            if count == 0 {
                frame.render_widget(Paragraph::new("No items to preview"), body);
            }
            for (n, row) in page
                .entries
                .iter()
                .enumerate()
                .skip(start)
                .take(usize::from(body.height))
            {
                let area = Rect::new(body.x, body.y + (n - start) as u16, body.width, 1);
                draw_row(frame, area, row, index == n, offset + n + 1);
            }
            let note = if page.limited {
                "Limited list · Read only".into()
            } else if page.next.is_some() {
                format!("{}–{} · More · Read only", offset + 1, offset + count)
            } else if offset > 0 && count == 1 {
                format!("Item {} · Read only", offset + 1)
            } else if offset > 0 {
                format!("{}–{} · Read only", offset + 1, offset + count)
            } else {
                "Read only".to_string()
            };
            (format!("Files · {}", folder.name), note)
        } else {
            ("Files".to_string(), "Checking access…".to_string())
        };
        frame.render_widget(Line::styled(title, accent), header);
        frame.render_widget(Line::styled(description, muted), status);
        ui::finish_frame(frame, no_color);
    }

    fn overlay(&self, viewport: Rect) -> Overlay {
        let mut layer = Overlay::for_viewport(viewport);
        if let Some(target) = self.image
            && let Some(File {
                content: Content(Body::Image(preview)),
                ..
            }) = &self.file
            && let Preview::Image { image, .. } = preview.as_ref()
        {
            layer.place(image, target);
        }
        layer
    }
}

fn draw_row(frame: &mut Frame, area: Rect, row: &Row, selected: bool, ordinal: usize) {
    use unicode_width::UnicodeWidthStr;
    let folder = matches!(row.kind, Kind::Folder);
    let marker = if selected { "›" } else { " " };
    let mut text = format!(
        "{marker} {ordinal:>2} {} {}",
        if folder { "▸" } else { " " },
        row.name
    );
    let width = usize::from(area.width);
    if text.width() > width {
        while !text.is_empty() && text.width() >= width {
            text.pop();
        }
        text.push('…');
    } else if width >= 58 {
        let detail = match &row.kind {
            Kind::Folder => "Folder".to_string(),
            Kind::File { bytes, mime, .. } => format!("{mime} · {bytes} B"),
        };
        let gap = width.saturating_sub(text.width() + detail.width());
        if gap >= 2 {
            text.push_str(&" ".repeat(gap));
            text.push_str(&detail);
        }
    }
    let style = if selected {
        Style::new()
            .bg(color(surface::SELECTION))
            .fg(color(surface::PAPER))
            .add_modifier(Modifier::BOLD)
    } else if folder {
        Style::new().fg(color(surface::ACCENT))
    } else {
        Style::new().fg(color(surface::PAPER))
    };
    frame.render_widget(Paragraph::new(text).style(style), area);
}

pub fn run(mut send: impl FnMut(Request) -> bool, receive: Receiver<Response>) -> io::Result<i32> {
    let signals = ExitSignals::watch()?;
    let mut guard = TerminalGuard::enter()?;
    let features = graphics::detect_terminal(None);
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut viewer = Viewer::default();
    let mut action = viewer.open();
    let mut next = Instant::now();
    let mut redraw = true;
    loop {
        if let Some(signal) = signals.received() {
            return Ok(128 + signal);
        }
        match action {
            Action::Close => break,
            Action::Draw => redraw = true,
            Action::Send(request) => {
                redraw |= viewer.hidden || !matches!(request, Request::Check(_));
                if !send(request) {
                    viewer.withdraw();
                    redraw = true;
                }
            }
            Action::None => {}
        }
        if !viewer.failed {
            match receive.try_recv() {
                Ok(reply) => {
                    redraw |= viewer.hidden || !matches!(reply, Response::Current(_));
                    viewer.receive(reply);
                    redraw |= viewer.failed;
                    next = Instant::now() + Duration::from_secs(1);
                }
                Err(TryRecvError::Disconnected) => {
                    viewer.withdraw();
                    redraw = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if redraw {
            terminal
                .backend_mut()
                .write_all(graphics::SYNC_BEGIN.as_bytes())?;
            let area = terminal
                .draw(|frame| viewer.draw(frame, features.no_color))?
                .area;
            if features.graphics == GraphicsMode::KittyGraphics {
                let overlay = viewer.overlay(area);
                terminal
                    .backend_mut()
                    .write_all(overlay.changes(&guard.overlay).as_bytes())?;
                guard.overlay = overlay;
            }
            terminal
                .backend_mut()
                .write_all(graphics::SYNC_END.as_bytes())?;
            terminal.backend_mut().flush()?;
            redraw = false;
        }
        if (viewer.returning || Instant::now() >= next)
            && !viewer.failed
            && (!viewer.hidden || viewer.returning)
            && viewer.pending.is_none()
            && viewer.checking.is_none()
        {
            action = viewer.check();
            continue;
        }
        action = if event::poll(Duration::from_millis(66))? {
            viewer.event(event::read()?)
        } else {
            Action::None
        };
    }
    Ok(0)
}
