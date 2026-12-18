// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::super::{Request, Shared, TuiState};
use super::{Action, Answer, LIFETIME, MAX_GAP, Page, Panel, Picture, Query, Stamp};
use crate::graphics::{GraphicsMode, Overlay};
use crate::ui::color;
use crossterm::event::KeyCode as Key;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Wrap},
};
use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};
use tiny_skia::{IntRect, Pixmap};
use vapor_proto::TaskRecord;

#[path = "controls.rs"]
mod controls;
pub(crate) use controls::Target;

#[derive(Clone, Debug, Default)]
pub(in crate::app::panel) struct View(Option<Box<Visit>>);

#[derive(Clone, Debug)]
struct Visit {
    request: Query,
    page: Option<Page>,
    image: Option<Arc<Picture>>,
    placement: Cell<Option<(Rect, Option<IntRect>)>>,
    checked: Option<Stamp>,
    status: &'static str,
    zoom: bool,
    x: u32,
    y: u32,
}

impl View {
    pub(in crate::app::panel) fn recheck(&self, now: Instant) -> Option<Request> {
        let v = self.0.as_ref()?;
        (now.saturating_duration_since(v.checked?.tick) >= RECHECK)
            .then(|| Request::Browser(Box::new(v.validation())))
    }

    pub(in crate::app::panel) fn changed(&self, panel: &Panel) -> bool {
        self.0
            .as_ref()
            .is_some_and(|v| !v.request.still_pinned(panel))
    }

    pub(in crate::app::panel) fn receive(
        &mut self,
        request: &Query,
        answer: Option<Answer>,
        tasks: &[TaskRecord],
    ) {
        let Some(v) = self.0.as_mut() else {
            return;
        };
        if !v.current(Instant::now()) {
            v.clear(EXPIRED);
            return;
        }
        if &v.request != request && v.validation() != *request {
            return;
        }
        let Some(answer) = answer.filter(|a| {
            a.action == request.action
                && request.owns(tasks, Some(&a.page.link))
                && request.owns(tasks, None)
        }) else {
            v.clear("Tab unavailable or changed. Check the pin and try again.");
            return;
        };
        v.checked = Some(Stamp::now());
        v.status = match answer.action {
            Action::Validate => return,
            Action::Focus => "Opened the same tab in Vapor Browser.",
            Action::Point => "Choose an element in Vapor Browser.",
            Action::Inspect if answer.pixels.is_some() => "Local preview",
            Action::Inspect if answer.page.request_id.is_some() => {
                "Continue the request in Vapor Browser."
            }
            Action::Inspect => "This page has no preview.",
        };
        v.image = answer.pixels;
        v.page = Some(answer.page);
    }
}

impl Shared {
    pub(in crate::app::panel) fn expire_browser(&mut self, now: Instant) {
        if let Some(v) = self.browser.0.as_mut()
            && v.request.issued.is_some()
            && !v.current(now)
        {
            v.clear(EXPIRED);
            self.cancel_browser_requests();
        }
    }

    pub(in crate::app) fn close_browser(&mut self) {
        self.browser = View::default();
        self.cancel_browser_requests();
    }

    fn cancel_browser_requests(&mut self) {
        if matches!(self.next, Some(Request::Browser(_))) {
            self.next = None;
        }
        if matches!(self.pending.as_deref(), Some(Request::Browser(_))) {
            self.pending = None;
        }
    }
}

impl TuiState {
    fn inspect_browser(&self) -> Option<Query> {
        let panel = &self.panel;
        if !self.terminal_focused()
            || !self.owns_panel()
            || panel.collapsed
            || panel.picker.is_some()
            || panel.title.is_some()
            || panel.return_to_turn.is_some()
        {
            return None;
        }
        let query = Query::start(
            panel.panel.as_ref()?,
            panel.active()?,
            self.selected_task()?,
            self.graphics_mode == GraphicsMode::KittyGraphics && !self.no_color,
        )?;
        query.owns(&self.tasks, None).then_some(query)
    }

    pub(crate) fn can_expand_browser(&self) -> bool {
        self.inspect_browser().is_some()
    }

    pub(crate) fn browser_expanded(&self) -> bool {
        self.panel_focused() && self.panel.browser.0.is_some()
    }

    pub(in crate::app) fn check_browser_owner(&mut self) {
        if let Some(v) = self.panel.browser.0.as_ref()
            && (!v.request.owns(&self.tasks, None)
                || !v
                    .request
                    .owns(&self.tasks, v.page.as_ref().map(|p| &p.link)))
        {
            self.panel.close_browser();
            self.frame.borrow_mut().clear();
        }
    }

    pub fn pending_browser(&self, query: &Arc<Request>) -> bool {
        self.browser_expanded()
            && self
                .panel
                .pending
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, query))
    }

    // spec[impl view.browser.expand]
    pub(in crate::app::panel) fn browser_key(&mut self, key: Key) -> bool {
        if !self.browser_expanded() {
            if key != Key::Char('e') || !self.panel_focused() {
                return false;
            }
            let Some(mut request) = self.inspect_browser() else {
                return false;
            };
            if self.panel.changing_tabs() || self.panel.next.is_some() {
                return true;
            }
            request.issued = Some(Stamp::now());
            self.panel.browser.0 = Some(Box::new(Visit {
                request: request.clone(),
                page: None,
                image: None,
                placement: Cell::new(None),
                status: "Checking this tab…",
                checked: None,
                zoom: false,
                x: 0,
                y: 0,
            }));
            self.panel.next = Some(Request::Browser(Box::new(request)));
            self.frame.borrow_mut().clear();
            return true;
        }
        if matches!(key, Key::Esc | Key::Char('e' | 'v')) {
            self.panel.close_browser();
            self.frame.borrow_mut().clear();
            return true;
        }
        let panel = &mut self.panel;
        if matches!(key, Key::Char('r' | 'o' | 'c'))
            && matches!(panel.pending.as_deref(), Some(Request::Browser(q)) if q.action==Action::Validate)
        {
            panel.pending = None;
        }
        let Some(v) = panel.browser.0.as_mut() else {
            return true;
        };
        if !v.fresh() {
            return true;
        }
        match key {
            Key::Char('z') if v.image.is_some() => {
                v.zoom = !v.zoom;
                v.x = 1;
                v.y = 1;
            }
            Key::Left if v.zoom => v.x = v.x.saturating_sub(1),
            Key::Right if v.zoom => v.x = (v.x + 1).min(2),
            Key::Up if v.zoom => v.y = v.y.saturating_sub(1),
            Key::Down if v.zoom => v.y = (v.y + 1).min(2),
            Key::Char(k @ ('r' | 'o' | 'c')) if panel.next.is_none() && panel.pending.is_none() => {
                let Some(page) = v.page.as_ref() else {
                    return true;
                };
                v.request.action = match k {
                    'r' => Action::Inspect,
                    'o' => Action::Focus,
                    'c' if page.can_pick => Action::Point,
                    _ => return true,
                };
                v.request.seen = Some(page.clone());
                v.status = "Rechecking this document…";
                v.request.issued = Some(Stamp::now());
                v.checked = None;
                v.placement.set(None);
                v.image = None;
                v.page = None;
                v.zoom = false;
                panel.next = Some(Request::Browser(Box::new(v.request.clone())));
            }
            _ => {}
        }
        true
    }

    pub(crate) fn browser_overlay(&self, out: &mut Overlay) {
        if let Some(v) = self.panel.browser.0.as_deref()
            && v.fresh()
            && let Some((rect, crop)) = v.placement.get()
            && let Some(image) = v.image.as_ref().and_then(|p| p.kitty.as_ref())
        {
            out.place_region(image, rect, crop);
        }
    }

    pub(crate) fn draw_browser(&self, frame: &mut Frame) -> bool {
        if !self.browser_expanded() {
            return false;
        }
        let Some(v) = self.panel.browser.0.as_ref() else {
            return false;
        };
        let area = frame.area();
        v.placement.set(None);
        if area.is_empty() {
            return true;
        }
        let fresh = v.fresh();
        let page = v.page.as_ref().filter(|_| fresh);
        let image = v.image.as_deref().filter(|_| fresh);
        let status = if v.checked.is_some() && !fresh {
            EXPIRED
        } else {
            v.status
        };
        let title = Style::new()
            .fg(color(vapor_proto::surface::ACCENT))
            .add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::styled(
            format!(
                "Browser   {}",
                v.request.pin.target.as_deref().unwrap_or("")
            ),
            title,
        )];
        if let Some(page) = page {
            lines.push(Line::raw(&page.origin));
        }
        lines.push(Line::raw(status));
        let foot = v.draw_keys(self, frame, page);
        let wrap = Wrap { trim: true };
        let header = Paragraph::new(lines).wrap(wrap);
        let top = (header.line_count(area.width) as u16).min(area.height - foot);
        frame.render_widget(
            header,
            Rect {
                height: top,
                ..area
            },
        );
        if let Some(image) = image {
            let room = Rect {
                y: area.y + top,
                height: area.height - top - foot,
                ..area
            };
            let pixels = &image.raster;
            let crop = v.zoom.then(|| v.crop(pixels)).flatten();
            let (w, h) = crop.map_or((pixels.width(), pixels.height()), |r| {
                (r.width(), r.height())
            });
            let target = preview_area(room, w, h);
            crate::canvas::draw_region(frame, target, pixels, crop, self.no_color);
            v.placement.set(Some((target, crop)));
        }
        true
    }
}

const RECHECK: Duration = Duration::from_secs(2);
const EXPIRED: &str = "Preview expired. Reopen the tab.";

impl Visit {
    fn clear(&mut self, status: &'static str) {
        self.image = None;
        self.placement.set(None);
        self.request.seen = None;
        self.page = None;
        self.request.issued = None;
        self.checked = None;
        self.status = status;
    }

    // Check the tab and its owner again without asking for another picture.
    // A successful check never extends the lifetime of the original image.
    fn validation(&self) -> Query {
        Query {
            action: Action::Validate,
            seen: self.page.clone(),
            ..self.request.clone()
        }
    }

    fn current(&self, now: Instant) -> bool {
        self.request.issued.is_some_and(|t| t.within(now, LIFETIME))
            && self.checked.is_none_or(|t| t.within(now, MAX_GAP))
    }

    fn fresh(&self) -> bool {
        self.checked.is_some() && self.current(Instant::now())
    }

    fn crop(&self, image: &Pixmap) -> Option<IntRect> {
        let width = image.width().div_ceil(2);
        let height = image.height().div_ceil(2);
        let x = (image.width() - width) * self.x / 2;
        let y = (image.height() - height) * self.y / 2;
        IntRect::from_xywh(x as i32, y as i32, width, height)
    }
}

// Cells are twice as tall as they are wide. Keep the whole page visible
// between the title and the keys, including after a terminal resize.
fn preview_area(room: Rect, w: u32, h: u32) -> Rect {
    if room.is_empty() {
        return Rect::default();
    }
    let cols = (u32::from(room.height) * 2 * w / h).clamp(1, u32::from(room.width)) as u16;
    let rows = (u32::from(cols) * h)
        .div_ceil(2 * w)
        .clamp(1, u32::from(room.height)) as u16;
    Rect::new(
        room.x + (room.width - cols) / 2,
        room.y + (room.height - rows) / 2,
        cols,
        rows,
    )
}
