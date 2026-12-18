// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only the selected conversation can reveal a private result. Bind responses
//! to both the current turn and this opening of the reader.

use super::{SessionSource, TuiAction, TuiState};
use crate::{
    document::{Document, row_starts},
    graphics::{KittyImage, Overlay},
    pointer::WidgetId,
    ui::color,
};
use crossterm::event::KeyCode as Key;
use ratatui::{Frame, layout::Rect, style::Style, text::Line, widgets::Paragraph};
use std::{
    cell::RefCell,
    sync::Arc,
    time::{Duration, Instant},
};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::{
    ViewportClass,
    chapters::{AttachmentQuery, AttachmentReport, TurnQuery, TurnReport},
    surface,
};

#[derive(Debug, Clone, Default)]
pub(crate) struct Reading {
    width: usize,
    starts: Vec<usize>,
    offset: usize,
    last: usize,
    step: usize,
    pending_end: bool,
}

impl Reading {
    pub(super) fn at_edge(&self, key: Key) -> bool {
        self.width > 0
            && match key {
                Key::Up | Key::PageUp => self.offset == 0,
                Key::Down | Key::PageDown => self.offset == self.last,
                _ => false,
            }
    }

    pub(super) fn start_at_end(&mut self) {
        self.offset = self.last;
        self.pending_end = true;
    }

    pub(crate) fn key(&mut self, key: Key) -> bool {
        self.offset = match key {
            Key::Home => 0,
            Key::End => self.last,
            Key::PageDown => self.offset.saturating_add(self.step).min(self.last),
            Key::PageUp => self.offset.saturating_sub(self.step),
            Key::Down => self.offset.saturating_add(1).min(self.last),
            Key::Up => self.offset.saturating_sub(1),
            _ => return false,
        };
        // A resize can arrive just before End, while the last painted
        // frame still fits on one screen and has no scroll range.
        self.pending_end = key == Key::End;
        true
    }

    pub(super) fn layout(&mut self, area: Rect, body: &Document) {
        let width = usize::from(area.width);
        let body = body.for_width(width);
        let bottom =
            std::mem::take(&mut self.pending_end) || (self.offset > 0 && self.offset == self.last);
        if self.width != width {
            let byte = self.starts.get(self.offset).copied().unwrap_or_default();
            let text = body.text();
            self.width = width;
            self.starts = row_starts(text.strip_suffix('\n').unwrap_or(text), width);
            self.offset = self
                .starts
                .partition_point(|n| *n <= byte)
                .saturating_sub(1);
        }
        let visible = usize::from(area.height);
        self.step = visible.saturating_sub(1).max(1);
        self.last = self.starts.len().saturating_sub(visible);
        self.offset = if bottom {
            self.last
        } else {
            self.offset.min(self.last)
        };
    }

    pub(super) fn seek(&mut self, offset: usize) {
        self.pending_end = false;
        self.offset = offset.min(self.last);
    }

    pub(super) fn draw_scrollable(
        &mut self,
        state: &TuiState,
        frame: &mut Frame,
        pane: crate::scroll::Pane,
        area: Rect,
        body: &Document,
    ) -> (usize, usize) {
        self.draw(frame, area, body);
        let count = self.starts.len();
        state.document(frame, pane, area, self.offset, count);
        (self.offset, count)
    }

    pub(crate) fn draw(&mut self, frame: &mut Frame, area: Rect, body: &Document) {
        if area.is_empty() {
            return;
        }
        self.layout(area, body);
        let visible = usize::from(area.height);
        let body = body.for_width(self.width);
        let lines = (self.offset..(self.offset + visible).min(self.starts.len()))
            .map(|idx| body.row(&self.starts, idx))
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines), area);
    }
}

#[derive(Clone)]
pub(crate) struct Original {
    source: SessionSource,
    query: Arc<TurnQuery>,
    loading: bool,
    report: Option<Arc<TurnReport>>,
    check_at: Option<Instant>,
    checking: Option<Arc<TurnQuery>>,
    body: Option<Arc<Document>>,
    reading: RefCell<Reading>,
    caption: Option<Box<Caption>>,
    index: usize,
    files: Vec<String>,
    file_index: usize,
    diagram_reading: RefCell<Reading>,
    readings: Vec<vapor_library::references::Chip>,
    reading_index: usize,
    media: Option<Arc<AttachmentQuery>>,
    saving: bool,
    preview: Option<Arc<Preview>>,
}

#[derive(Clone)]
struct Caption {
    body: Document,
    reading: RefCell<Reading>,
}

impl std::fmt::Debug for Original {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Original").finish_non_exhaustive()
    }
}

pub enum Preview {
    Image {
        pixels: tiny_skia::Pixmap,
        image: KittyImage,
    },
    Diagram(Box<diagram::Diagram>),
    Saved(String),
    Unsupported,
    Missing,
}

mod diagram;
mod raster;

pub(super) fn browser_picture(bytes: &[u8]) -> Option<tiny_skia::Pixmap> {
    // The companion captures a 420-point wide preview. Even at 3x this is
    // smaller than a full-size original. Check dimensions before decoding.
    bytes
        .starts_with(b"\xff\xd8\xff")
        .then(|| raster::jpeg(bytes, 1260))?
}

/// The host verifies the bytes against their source. Recheck the exact turn,
/// source revision, and attachment ID before decoding them in the worker.
// spec[impl summary.media.render] spec[impl summary.media.context]
pub fn preview_attachment(query: &AttachmentQuery, report: &AttachmentReport) -> Option<Preview> {
    use base64::Engine;
    if report.kind != "diagram" {
        return preview_png(query, report);
    }
    if !query.accepts(report)
        || report.base64.len() > vapor_proto::chapters::MAX_ORIGINAL_BYTES.div_ceil(3) * 4
    {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&report.base64)
        .ok()?;
    let drawing = diagram::Diagram::decode(&report.media_type, &bytes)?;
    Some(Preview::Diagram(Box::new(drawing)))
}

/// Decode outside the terminal loop. Only bounded, freshly encoded pixels
/// reach the terminal, never the original byte stream or an untrusted URI.
pub fn preview_png(query: &AttachmentQuery, report: &AttachmentReport) -> Option<Preview> {
    use base64::Engine;

    if report.kind != "image" || !query.accepts(report) {
        return None;
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(&report.base64)
        .ok()?;
    decode_preview(&data, Some(&report.media_type), 9)
}

pub fn file_png(data: &[u8]) -> Option<Preview> {
    decode_preview(data, None, 10)
}

fn decode_preview(data: &[u8], mime: Option<&str>, slot: u8) -> Option<Preview> {
    use tiny_skia::{Pixmap, PixmapPaint, Transform};
    let pixmap = raster::decode(data, mime)?;
    let (w, h) = (pixmap.width(), pixmap.height());
    let scale = (960.0 / w.max(h) as f32).min(1.0);
    let width = ((w as f32 * scale) as u32).max(1);
    let height = ((h as f32 * scale) as u32).max(1);
    let mut thumbnail = Pixmap::new(width, height)?;
    thumbnail.draw_pixmap(
        0,
        0,
        pixmap.as_ref(),
        &PixmapPaint::default(),
        Transform::from_scale(scale, scale),
        None,
    );
    let image = KittyImage::new(slot, &thumbnail)?;
    Some(Preview::Image {
        pixels: thumbnail,
        image,
    })
}

// Only complete Vapor File IDs in the verified response can be pinned.
// Never interpret a local path or a URL as an instruction to fetch bytes.
fn referenced_files(text: &str) -> Vec<String> {
    let mut files = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || ",;'\"[](){}`".contains(c)) {
        let word = word.strip_suffix('.').unwrap_or(word);
        if word.strip_prefix("f_").is_some_and(|id| {
            id.len() == 26
                && id
                    .bytes()
                    .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
        }) && !files.iter().any(|f| f == word)
        {
            files.push(word.to_owned());
            if files.len() == 16 {
                break;
            }
        }
    }
    files
}

impl Original {
    fn reference_index(&self, key: Key) -> usize {
        if matches!(key, Key::Char('f') | Key::F(6)) {
            self.file_index
        } else {
            self.reading_index
        }
    }

    fn diagram(&self) -> Option<&diagram::Diagram> {
        match self.preview.as_deref()? {
            Preview::Diagram(diagram) => Some(diagram),
            _ => None,
        }
    }

    fn active_reader(&self) -> &RefCell<Reading> {
        if let Some(caption) = &self.caption {
            &caption.reading
        } else if self.diagram().is_some() {
            &self.diagram_reading
        } else {
            &self.reading
        }
    }

    fn fetch(&mut self, save: bool) -> Option<TuiAction> {
        let report = self.report.as_ref()?;
        let item = report.attachments.get(self.index)?;
        let request = Arc::new(
            self.query
                .attachment(report.source_revision.clone(), item.id.clone()),
        );
        self.media = Some(Arc::clone(&request));
        self.saving = save;
        self.preview = None;
        Some(TuiAction::ReadAttachment { request, save })
    }
}

impl TuiState {
    pub(crate) fn current_turn(&self) -> Option<TurnQuery> {
        if let Some(reader) = &self.chapters {
            return reader.turn_query();
        }
        if self.workspace != WorkspaceTab::Sessions
            || self.editor != InputMode::Normal
            || !(self.detail_open || self.sessions.viewport == ViewportClass::Regular)
        {
            return None;
        }
        let task = self.selected_task()?;
        let row = self.session_summary(task)?;
        // A local status has no readable original. Keep the
        // identity available only to collapse an earlier, open result.
        if row.pending_turn.is_none()
            && row.reply_excerpt.is_none()
            && !vapor_proto::chapters::has_original(&row.latest_turn.summary)
            && self
                .original
                .as_ref()
                .is_none_or(|open| open.query.turn >= row.latest_turn.turn)
        {
            return None;
        }
        let turn = row.reply_excerpt.as_ref().unwrap_or(&row.latest_turn);
        let (turn, exchange) = row
            .pending_turn
            .as_ref()
            .map(|p| (p.turn, &p.exchange_id))
            .unwrap_or((turn.turn, &turn.exchange_id));
        let query = TurnQuery {
            host_id: task.host_id.as_ref()?.0.clone(),
            task_id: task.id.clone(),
            session_id: row.session_id.clone()?,
            trail_session_id: row.trail_session_id.clone()?,
            turn,
            exchange_id: exchange.clone(),
        };
        query.valid().then_some(query)
    }

    fn current_original(&self) -> Option<&Original> {
        let reading = self.original.as_ref()?;
        let active = self.current_turn()?;
        // Keep reading an earlier turn as the same conversation advances.
        // Replacement, withdrawal, or a correction at the same turn closes it.
        (reading.source.matches(self.selected_task()?)
            && (active == *reading.query
                || (self.chapters.is_none()
                    && active.turn > reading.query.turn
                    && active.trail_session_id == reading.query.trail_session_id
                    && active.host_id == reading.query.host_id
                    && active.session_id == reading.query.session_id
                    && active.task_id == reading.query.task_id)))
            .then_some(reading)
    }

    /// The compact row cannot confirm the displayed revision. Check only the
    /// open original, once per normal summary interval, with no media reads.
    pub fn original_check(&mut self, now: Instant) -> Option<Arc<TurnQuery>> {
        self.recheck_original();
        let reading = self.original.as_mut()?;
        let due = reading.check_at?;
        if now < due {
            return None;
        }
        // Bound time from the scheduled check, even after a stalled event
        // loop or a recording that paused background requests.
        if now >= due + Self::CHECK_TIMEOUT {
            self.withhold_original();
            return None;
        }
        if reading.checking.is_none() && !self.voice.recording() {
            // Give every check a new identity. A prior result must never
            // satisfy a later check, even for the very same exchange.
            reading.checking = Some(Arc::new((*reading.query).clone()));
        }
        reading.checking.clone()
    }

    const CHECK_TIMEOUT: Duration = Duration::from_secs(4);

    pub fn finish_original_check(
        &mut self,
        check: &Arc<TurnQuery>,
        report: Option<TurnReport>,
        now: Instant,
    ) {
        self.recheck_original();
        let Some(reading) = self
            .original
            .as_mut()
            .filter(|r| r.checking.as_ref().is_some_and(|q| Arc::ptr_eq(q, check)))
        else {
            return;
        };
        if reading
            .check_at
            .is_some_and(|due| now < due + Self::CHECK_TIMEOUT)
            && report
                .as_ref()
                .is_some_and(|fresh| Some(fresh) == reading.report.as_deref())
        {
            reading.checking = None;
            reading.check_at = Some(now + super::SummaryRead::REFRESH_INTERVAL);
        } else {
            self.withhold_original();
        }
    }

    fn withhold_original(&mut self) {
        let Some(reading) = &self.original else {
            return;
        };
        let task = &reading.query.task_id;
        // Invalidate the pending batch without erasing unrelated results.
        // Clearing the last visible set schedules a fresh read on the next frame.
        self.summary_generation = self.summary_generation.wrapping_add(1);
        self.last_visible = Default::default();
        if let Some(batch) = &mut self.summaries {
            batch.sessions.retain(|s| s.task_id != *task);
        }
        self.close_chapters();
        self.close_original();
        if !self.browser.query().is_empty() {
            self.present();
        }
        self.status_message = Some("Original closed. Reopen.".into());
    }

    pub(super) fn viewing_attachment_detail(&self) -> bool {
        self.current_original()
            .is_some_and(|o| o.caption.is_some() || o.diagram().is_some())
    }

    pub(super) fn recheck_original(&mut self) {
        if self.original.is_some() && self.current_original().is_none() {
            self.close_original();
        }
    }

    // A temporary reading belongs to the original, including requests still
    // in flight. Retire both and their hit targets on every close or withdrawal.
    pub(super) fn close_original(&mut self) {
        if self.original.take().is_some() {
            self.panel.restore_turn();
            self.frame.borrow_mut().clear();
        }
    }

    pub(super) fn toggle_original(&mut self) -> Option<TuiAction> {
        if self.original.is_some() {
            self.close_original();
            return None;
        }
        let query = Arc::new(self.current_turn()?);
        self.frame.borrow_mut().clear();
        // A chapter keeps its own position under the original, including
        // when it was opened from the compact session list.
        if self.chapters.is_none() {
            self.detail_reader.clear();
            self.open_session_detail();
        }
        self.original = Some(Original {
            source: SessionSource::capture(self.selected_task()?),
            query: Arc::clone(&query),
            loading: true,
            report: None,
            check_at: None,
            checking: None,
            body: None,
            caption: None,
            reading: Default::default(),
            index: 0,
            files: Vec::new(),
            file_index: 0,
            diagram_reading: Default::default(),
            readings: Vec::new(),
            reading_index: 0,
            media: None,
            saving: false,
            preview: None,
        });
        Some(TuiAction::ReadOriginal(query))
    }

    pub(crate) fn click_reading_chip(
        &mut self,
        key: Key,
        query: &Arc<TurnQuery>,
        index: usize,
    ) -> Option<TuiAction> {
        let open = self.current_original()?;
        if !Arc::ptr_eq(&open.query, query) || open.reference_index(key) != index {
            return None;
        }
        self.handle_key(key)
    }

    pub(crate) fn retry_original(&mut self, shown: &Arc<TurnQuery>) -> Option<TuiAction> {
        self.recheck_original();
        let original = self.original.as_mut()?;
        if original.loading || original.report.is_some() || !Arc::ptr_eq(&original.query, shown) {
            return None;
        }
        // The conversation may have advanced. Re-read this exact exchange with
        // a fresh request identity so a late answer cannot satisfy the retry.
        original.query = Arc::new((**shown).clone());
        original.loading = true;
        self.frame.borrow_mut().clear();
        Some(TuiAction::ReadOriginal(Arc::clone(&original.query)))
    }

    pub(crate) fn original_key(&mut self, key: Key) -> Option<TuiAction> {
        self.recheck_original();
        let original = self.original.as_mut()?;
        if original.caption.is_some() || key == Key::Char('c') {
            if key == Key::Char('c') {
                let item = original.report.as_ref()?.attachments.get(original.index)?;
                if !self
                    .frame
                    .borrow()
                    .contains(&WidgetId::Attachment(key, item.id.clone()))
                {
                    return None;
                }
                if original.caption.is_none() {
                    // A caption is untrusted plain text, never another source
                    // of links, file references or input instructions.
                    let mut body = Document::default();
                    body.push(
                        &crate::forum_panel::clean(&item.label, false),
                        Style::default(),
                    );
                    original.caption = Some(Box::new(Caption {
                        body,
                        reading: RefCell::default(),
                    }));
                    self.frame.borrow_mut().clear();
                    return None;
                }
            }
            if matches!(key, Key::Esc | Key::Char('c')) {
                original.caption = None;
                self.frame.borrow_mut().clear();
            } else {
                original.active_reader().borrow_mut().key(key);
            }
            return None;
        }
        if key == Key::Esc {
            if let Some(original) = self.original.as_mut()
                && original.diagram().is_some()
            {
                original.preview = None;
                self.frame.borrow_mut().clear();
                return None;
            }
            self.close_original();
            return None;
        }
        if key == Key::Char('r') {
            let shown = self.original.as_ref()?.query.clone();
            return self.retry_original(&shown);
        }
        let original = self.original.as_mut()?;
        if matches!(key, Key::Char('f') | Key::F(6) | Key::Char('l') | Key::F(7)) {
            let shown =
                WidgetId::ReadingChip(key, original.query.clone(), original.reference_index(key));
            if original.diagram().is_some() || !self.frame.borrow().contains(&shown) {
                return None;
            }
        }
        if matches!(key, Key::Char('f') | Key::F(6))
            && let Some(id) = original.files.get(original.file_index)
        {
            if key == Key::Char('f') {
                let id = id.clone();
                self.pin_referenced_file(id);
                return None;
            }
            if key == Key::F(6) {
                original.file_index = (original.file_index + 1) % original.files.len();
                return None;
            }
        }
        if matches!(key, Key::Char('l') | Key::F(7))
            && let Some(chip) = original.readings.get(original.reading_index)
        {
            if key == Key::F(7) {
                original.reading_index = (original.reading_index + 1) % original.readings.len();
            } else {
                let target = chip.target.clone();
                self.open_reading_chip(target);
            }
            return None;
        }
        let attachments = &original.report.as_ref()?.attachments;
        if let Key::Char(command @ ('[' | ']' | 'm' | 's')) = key {
            let item = attachments.get(original.index)?;
            // A wheel, resize, or previous key can change the visible item
            // before repaint. Keyboard and pointer use the same controls.
            let action = if command == '[' { ']' } else { command };
            let target = WidgetId::Attachment(Key::Char(action), item.id.clone());
            if !self.frame.borrow().contains(&target) {
                return None;
            }
            let n = attachments.len();
            match key {
                Key::Char('[' | ']') => {
                    original.index = if key == Key::Char('[') {
                        (original.index + n - 1) % n
                    } else {
                        (original.index + 1) % n
                    };
                    original.media = None;
                    original.preview = None;
                    return None;
                }
                Key::Char('m') if original.diagram().is_some() => {
                    original.preview = None;
                    self.frame.borrow_mut().clear();
                    return None;
                }
                Key::Char('m') if original.media.is_none() => return original.fetch(false),
                Key::Char('s') if original.media.is_none() => return original.fetch(true),
                _ => {}
            }
        }
        original.active_reader().borrow_mut().key(key);
        None
    }

    pub fn finish_original(&mut self, query: &Arc<TurnQuery>, report: Option<TurnReport>) {
        self.recheck_original();
        let Some(reading) = self
            .original
            .as_mut()
            .filter(|r| r.loading && Arc::ptr_eq(query, &r.query))
        else {
            return;
        };
        reading.loading = false;
        if let Some(report) = report.filter(|r| query.accepts(r)) {
            if self.chapters.is_none() {
                reading.files = referenced_files(&report.response);
                reading.readings = vapor_library::references::readings(&report.response);
            }
            let body = if reading.readings.is_empty() {
                Document::read(&report.response)
            } else {
                Document::reply(&report.response)
            };
            reading.body = Some(Arc::new(body));
            reading.report = Some(Arc::new(report));
            reading.check_at = Some(Instant::now() + super::SummaryRead::REFRESH_INTERVAL);
        }
    }

    pub fn finish_attachment(&mut self, query: &Arc<AttachmentQuery>, preview: Preview) {
        self.recheck_original();
        if let Some(reading) = self.original.as_mut()
            && reading
                .media
                .as_ref()
                .is_some_and(|q| Arc::ptr_eq(q, query))
        {
            reading.media = None;
            reading.diagram_reading = Default::default();
            reading.preview = Some(Arc::new(preview));
            self.frame.borrow_mut().clear();
        }
    }

    pub(crate) fn original_button(&self, frame: &mut Frame, border: Rect) {
        if !self.detail_buttons() || self.current_turn().is_none() {
            return;
        }
        let label = if self.current_original().is_some() {
            " x Collapse "
        } else {
            " x Original "
        };
        let width = label.len() as u16;
        if border.width < width + 13 || border.height < 3 {
            return;
        }
        let rect = Rect::new(border.right() - width - 1, border.y, width, 1);
        frame.render_widget(
            Line::styled(label, Style::new().fg(color(surface::ACCENT))),
            rect,
        );
        self.record(rect, WidgetId::DetailPage(Key::Char('x')));
    }

    pub(crate) fn draw_original(&self, frame: &mut Frame, mut area: Rect, title: &str) -> bool {
        let Some(reading) = self.current_original() else {
            return false;
        };
        if area.is_empty() {
            return true;
        }
        let accent = Style::new().fg(color(surface::ACCENT));
        let muted = Style::new().fg(color(surface::MUTED));
        let title = if self
            .current_turn()
            .is_some_and(|q| q.turn > reading.query.turn)
        {
            format!("New turn · {title}")
        } else {
            title.to_owned()
        };
        let item = reading
            .report
            .as_ref()
            .and_then(|r| r.attachments.get(reading.index));
        let buttons = self.detail_buttons();
        let keys = self.detail_shortcuts();
        if let Some(caption) = &reading.caption
            && let Some(item) = item
        {
            if area.height > 1 {
                let header = Rect { height: 1, ..area };
                frame.render_widget(
                    Line::styled(format!("{} · Caption", reading.index + 1), accent),
                    header,
                );
                let back = if keys { "c Back" } else { "Back" };
                if buttons && area.width >= back.len() as u16 {
                    let rect = Rect::new(
                        area.right() - back.len() as u16,
                        area.y,
                        back.len() as u16,
                        1,
                    );
                    frame.render_widget(Line::styled(back, accent), rect);
                    self.record(rect, WidgetId::Attachment(Key::Char('c'), item.id.clone()));
                }
                area.y += 1;
                area.height -= 1;
            }
            self.record(area, WidgetId::Original);
            caption.reading.borrow_mut().draw_scrollable(
                self,
                frame,
                crate::scroll::Pane::Original,
                area,
                &caption.body,
            );
            return true;
        }
        // On a short terminal prioritize the attachment and one line of
        // the response. The bottom border can hold its controls.
        if area.height >= 3 || (area.height == 2 && item.is_none()) {
            frame.render_widget(Line::styled(title, accent), area);
            area.y += 1;
            area.height -= 1;
        }
        let Some((report, body)) = reading.report.as_ref().zip(reading.body.as_ref()) else {
            if reading.loading {
                frame.render_widget(Line::styled("Opening original…", muted), area);
            } else if !buttons {
                frame.render_widget(Line::styled("Original unavailable", muted), area);
            } else {
                let status = match area.width {
                    30.. => "Original unavailable · ",
                    21.. => "Unavailable · ",
                    _ => "",
                };
                frame.render_widget(Line::styled(status, muted), area);
                let label = if keys { "r Retry" } else { "Retry" };
                let rect = Rect::new(
                    area.x + status.chars().count() as u16,
                    area.y,
                    label.len() as u16,
                    1,
                );
                frame.render_widget(Line::styled(label, accent), rect.intersection(area));
                if rect.right() <= area.right() {
                    self.record(rect, WidgetId::RetryOriginal(Arc::clone(&reading.query)));
                }
            }
            return true;
        };
        if let Some(item) = item
            && area.height >= 2
            && area.width >= 18
        {
            let count = report.attachments.len();
            let kind = if item.kind == "document" {
                "PDF"
            } else {
                &item.kind
            };
            let label = format!(
                "{}/{} · {} · {}",
                reading.index + 1,
                count,
                kind,
                crate::forum_panel::clean(&item.label, false)
            );
            // Keep the description with its media even on a phone-sized
            // terminal. Leave room for the controls and the response text.
            let caption = Paragraph::new(Line::styled(label, accent))
                .wrap(ratatui::widgets::Wrap { trim: true });
            let total = caption.line_count(area.width);
            let rows = total.min(usize::from((area.height / 3).max(1))) as u16;
            let mut width = area.width;
            if buttons && total > usize::from(rows) {
                let action = if keys { "c More" } else { "More" };
                let rect = Rect::new(
                    area.right() - action.len() as u16,
                    area.y,
                    action.len() as u16,
                    1,
                );
                frame.render_widget(Line::styled(action, accent), rect);
                self.record(rect, WidgetId::Attachment(Key::Char('c'), item.id.clone()));
                width -= rect.width + 1;
            }
            frame.render_widget(
                caption,
                Rect {
                    height: rows,
                    width,
                    ..area
                },
            );
            area.y += rows;
            area.height -= rows;
            let preview = reading.preview.as_deref();
            let compact = area.width < 32;
            let gap = if compact { " " } else { "  " };
            let diagram = item.kind == "diagram";
            let missing = matches!(preview, Some(Preview::Missing));
            let save = if missing
                && reading.saving
                && (!(diagram || item.kind == "image") || area.width >= 24)
            {
                "s Retry save"
            } else if compact {
                "s Save"
            } else {
                "s Save copy"
            };
            let open = if reading.diagram().is_some() {
                "m Back"
            } else if missing && !reading.saving {
                "m Retry"
            } else if compact {
                "m View"
            } else {
                "m Preview"
            };
            let save = if keys {
                save
            } else {
                save.trim_start_matches("s ")
            };
            let open = if keys {
                open
            } else {
                open.trim_start_matches("m ")
            };
            let hint = match preview {
                Some(Preview::Image { pixels, .. }) if area.height >= 3 => {
                    let room = Rect {
                        height: (area.height / 2).clamp(1, 9),
                        ..area
                    };
                    let target = crate::canvas::fit(room, pixels.width(), pixels.height());
                    crate::canvas::draw_pixels(frame, target, pixels, self.no_color);
                    self.frame.borrow_mut().attachment = Some(target);
                    area.y += target.height;
                    area.height -= target.height;
                    save.to_owned()
                }
                Some(Preview::Image { .. }) => save.to_owned(),
                Some(Preview::Saved(path)) => crate::forum_panel::clean(path, false),
                _ if reading.media.is_some() && reading.saving => "Saving copy…".to_owned(),
                _ if reading.media.is_some() => "Opening attachment…".to_owned(),
                Some(Preview::Unsupported) => format!("{save}{gap}No preview"),
                _ if item.kind != "image" && !diagram => save.to_owned(),
                _ => format!("{open}{gap}{save}"),
            };
            // Preserve the whole primary action on a short line. A bare
            // bracket is the last resort when the longer hint cannot fit.
            use unicode_width::UnicodeWidthStr;
            let available = usize::from(area.width).saturating_sub(hint.width() + gap.len());
            let next = if !keys {
                "Next"
            } else if available >= 6 {
                "] Next"
            } else {
                "[]"
            };
            let prev = if keys { "[ Prev" } else { "Prev" };
            let show_prev = available >= prev.len() + next.len() + gap.len();
            let controls = if !buttons
                && reading.media.is_none()
                && !matches!(preview, Some(Preview::Saved(_)))
            {
                if matches!(preview, Some(Preview::Unsupported)) {
                    "No preview".to_owned()
                } else {
                    String::new()
                }
            } else if buttons && count > 1 && show_prev {
                format!("{prev}{gap}{next}{gap}{hint}")
            } else if buttons && count > 1 {
                format!("{next}{gap}{hint}")
            } else {
                hint
            };
            let y = if area.height == 1 {
                area.bottom()
            } else {
                area.y
            };
            frame.render_widget(
                Line::styled(controls.as_str(), muted),
                Rect::new(area.x, y, area.width, 1),
            );
            let mut button = |text: &str, command| {
                if let Some(start) = controls.find(text) {
                    let width = text.width();
                    let col = controls[..start].width();
                    if col + width <= usize::from(area.width) {
                        let target = WidgetId::Attachment(Key::Char(command), item.id.clone());
                        let rect = Rect::new(area.x + col as u16, y, width as u16, 1);
                        frame.render_widget(
                            Line::styled(text, if self.hovered(&target) { accent } else { muted }),
                            rect,
                        );
                        self.record(rect, target);
                    }
                }
            };
            if buttons && count > 1 {
                if show_prev {
                    button(prev, '[');
                }
                button(next, ']');
            }
            if buttons && reading.media.is_none() && !matches!(preview, Some(Preview::Saved(_))) {
                button(open, 'm');
                button(save, 's');
            }
            if !controls.is_empty() && area.height > 1 {
                area.y += 1;
                area.height -= 1;
            }
        }
        if let Some(diagram) = reading.diagram() {
            let area = diagram.draw(self, frame, area);
            self.record(area, WidgetId::Original);
            reading.diagram_reading.borrow_mut().draw_scrollable(
                self,
                frame,
                crate::scroll::Pane::Original,
                area,
                &diagram.body,
            );
            return true;
        }
        if buttons
            && area.height >= 2
            && area.width >= 18
            && self.can_pin_reference()
            && let Some(file) = reading.files.get(reading.file_index)
        {
            let mut chip = |x, text: String, key| {
                let rect = Rect::new(x, area.y, text.chars().count() as u16, 1);
                frame.render_widget(Line::styled(text, accent), rect);
                self.record(
                    rect,
                    WidgetId::ReadingChip(key, reading.query.clone(), reading.file_index),
                );
            };
            let mut width = area.width;
            if reading.files.len() > 1 {
                let action = match (keys, width) {
                    (true, 34..) => "F6 Next",
                    (true, _) => "F6",
                    _ => "Next",
                };
                let next = format!(
                    "{action} {}/{}",
                    reading.file_index + 1,
                    reading.files.len()
                );
                width -= next.len() as u16 + 1;
                chip(area.x + width + 1, next, Key::F(6));
            }
            let action = match (keys, width) {
                (true, 20..) => "f Pin file",
                (false, 18..) => "Pin file",
                (true, _) => "f Pin",
                (false, _) => "Pin",
            };
            let suffix = (usize::from(width) - action.len() - 2).min(8);
            chip(
                area.x,
                format!("{action} …{}", &file[file.len() - suffix..]),
                Key::Char('f'),
            );
            area.y += 1;
            area.height -= 1;
        }
        // spec[impl library.reader.chip]
        if buttons
            && area.height >= 2
            && area.width >= 12
            && self.can_open_reading_chip()
            && let Some(chip) = reading.readings.get(reading.reading_index)
        {
            let next = if reading.readings.len() > 1 {
                format!(
                    "{} {}/{}",
                    if keys { "F7" } else { "Next" },
                    reading.reading_index + 1,
                    reading.readings.len()
                )
            } else {
                String::new()
            };
            let w = next.len() as u16;
            let room = area.width - w - u16::from(w > 0);
            let rect = Rect::new(area.x, area.y, room, 1);
            let label = crate::forum_panel::clean(&chip.label, false);
            let prefix = match (keys, room) {
                (true, 7..) => "l ↗ ",
                (true, 3..) => "l ",
                (false, 3..) => "↗ ",
                _ => "",
            };
            frame.render_widget(Line::styled(format!("{prefix}{label}"), accent), rect);
            self.record(
                rect,
                WidgetId::ReadingChip(Key::Char('l'), reading.query.clone(), reading.reading_index),
            );
            if w != 0 {
                let rect = Rect::new(area.right() - w, area.y, w, 1);
                frame.render_widget(Line::styled(next, accent), rect);
                self.record(
                    rect,
                    WidgetId::ReadingChip(Key::F(7), reading.query.clone(), reading.reading_index),
                );
            }
            area.y += 1;
            area.height -= 1;
        }
        self.record(area, WidgetId::Original);
        reading.reading.borrow_mut().draw_scrollable(
            self,
            frame,
            crate::scroll::Pane::Original,
            area,
            body,
        );
        true
    }

    pub(crate) fn seek_original(&self, offset: usize) {
        if let Some(reading) = self.current_original() {
            reading.active_reader().borrow_mut().seek(offset);
        }
    }

    pub(crate) fn attachment_click(&mut self, key: Key, id: &str) -> Option<TuiAction> {
        let reading = self.current_original()?;
        let shown = reading.report.as_ref()?.attachments.get(reading.index)?;
        if shown.id != id {
            return None;
        }
        self.original_key(key)
    }

    pub(crate) fn attachment_overlay(&self, out: &mut Overlay) {
        let Some(rect) = self.frame.borrow().attachment else {
            return;
        };
        match self.current_original().and_then(|o| o.preview.as_deref()) {
            Some(Preview::Image { image, .. }) => out.place(image, rect),
            Some(Preview::Diagram(diagram)) => {
                if let Some(image) = diagram.overlay() {
                    out.place(image, rect);
                }
            }
            _ => {}
        }
    }
}

#[test]
fn file_chips_match_only_whole_ids_and_bound_work() {
    let id = format!("f_{}", "1".repeat(26));
    let bad = format!(
        "a{id} {id}a é{id} https://example.org/{id} /tmp/{id} {id}.png a-{id} {} {}",
        "f_i".repeat(10),
        "f_l".repeat(10)
    );
    assert!(referenced_files(&bad).is_empty());
    for token in [
        format!("(`{id}`), {id}."),
        format!("{id}."),
        format!("[{id}]"),
    ] {
        assert_eq!(referenced_files(&token), [id.as_str()]);
    }
    assert_eq!(
        referenced_files(&(0..40).map(|i| format!("f_{i:026} ")).collect::<String>()).len(),
        16
    );
}

#[test]
fn preview_common_web_images_in_kitty_and_reject_a_mismatched_type() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    for (mime, pixels, width) in [
        (
            "image/jpeg",
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAABAAIDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAb/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAAAAAAAAAAAAAABgf/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCLAGVxf//Z",
            2,
        ),
        (
            "image/webp",
            "UklGRhwAAABXRUJQVlA4TA8AAAAvAQAAAAcQ/Y/+ByKi/wEA",
            2,
        ),
        (
            "image/gif",
            "R0lGODlhAQABAIAAAP8AAAAAACH5BAEAAAEALAAAAAABAAEAAAICRAEAOw==",
            1,
        ),
    ] {
        let bytes = STANDARD.decode(pixels).unwrap();
        let bitmap = raster::decode(&bytes, Some(mime)).unwrap();
        let first = bitmap.pixels()[0];
        assert!(first.red() > 220 && first.green() < 30 && first.blue() < 30);
        assert!(raster::decode(&bytes, Some("image/png")).is_none());
        let Some(Preview::Image {
            image,
            pixels: thumbnail,
        }) = file_png(&bytes)
        else {
            panic!("no preview for {mime}")
        };
        assert_eq!((thumbnail.width(), thumbnail.height()), (width, 1));
        let mut overlay = Overlay::default();
        overlay.place(&image, Rect::new(0, 0, 1, 1));
        let encoded = overlay.changes(&Overlay::default());
        assert!(encoded.contains("f=100"));
        assert!(!encoded.contains(pixels));
        assert!(file_png(&bytes[..bytes.len() / 2]).is_none());
    }
}
