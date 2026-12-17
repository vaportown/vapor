// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Identify a saved note using the same host response as its transcript.
//! The library can contain notes from a session that no longer exists.

use super::{App, Control, Document, Key, Reading, Subject, TuiState};
use crate::ui::color;
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use serde_json::Value;
use std::{cell::RefCell, sync::Arc};
use vapor_events::Timestamp;
use vapor_proto::surface;

pub(super) struct Info {
    personal: bool,
    source: &'static str,
    started: Option<String>,
    saved: String,
    duration: Option<u64>,
}

fn utc(seconds: u64) -> Option<String> {
    // Timestamp clamps out-of-range clocks. A note must report the exact time.
    if seconds >= 253_402_300_800 {
        return None;
    }
    let time = Timestamp::from_secs(seconds).to_string();
    Some(format!("{} {}", &time[..10], &time[11..19]))
}

impl Info {
    pub(super) fn read(row: &Value) -> Option<Self> {
        let source = match row["source"].as_str()? {
            "mac" => "Mac",
            "menu" => "Mac menu bar",
            "ios" => "iOS",
            "terminal" => "Terminal",
            _ => return None,
        };
        let started = match &row["started_at"] {
            Value::Null => None,
            at => Some(utc(at.as_u64()?)?),
        };
        let duration = match &row["duration_secs"] {
            Value::Null => None,
            n => Some(n.as_u64().filter(|&seconds| seconds <= 604_800)?),
        };
        Some(Self {
            personal: row.get("personal").map_or(Some(false), Value::as_bool)?,
            source,
            started,
            duration,
            saved: utc(row["created_at"].as_u64()?)?,
        })
    }

    pub(super) fn summary(&self) -> String {
        let when = self.started.as_ref().unwrap_or(&self.saved);
        if self.personal {
            format!("Personal note · {when} UTC")
        } else {
            format!("{when} UTC · {}", self.source)
        }
    }

    // spec[impl app.notes.open] spec[impl writing.meeting.recovery]
    pub(super) fn details(self, title: &str, subject: &Subject, summary: String) -> Box<Details> {
        let mut doc = Document::default();
        let plain = Style::new();
        let label = Style::new().fg(color(surface::MUTED));
        let kind = if self.personal {
            "Personal note"
        } else {
            "Meeting"
        };
        doc.push(
            &format!("{kind} · {} · UTC", self.source),
            Style::new().fg(color(surface::ACCENT)),
        );
        doc.push(&format!("\n{title}"), plain);
        let mut field = |name: &str, value: &str| {
            doc.push(&format!("\n{name:<9} "), label);
            doc.push(value, plain);
        };
        if !self.personal {
            field("Started", self.started.as_deref().unwrap_or("Not recorded"));
            let length = self
                .duration
                .map(|s| format!("{}h {:02}m {:02}s", s / 3600, s / 60 % 60, s % 60));
            field("Duration", length.as_deref().unwrap_or("Not recorded"));
        }
        field("Saved", &self.saved);
        field("Host", &subject.host_id);
        field("Session", &subject.id);
        Box::new(Details {
            summary,
            doc: Arc::new(doc),
            token: Arc::new(()),
            reading: None,
        })
    }
}

#[derive(Clone)]
pub(super) struct Details {
    pub(super) summary: String,
    pub(super) doc: Arc<Document>,
    token: Arc<()>,
    reading: Option<RefCell<Reading>>,
}

impl Details {
    fn toggle(&mut self) {
        self.token = Arc::new(());
        self.reading = self.reading.is_none().then(RefCell::default);
    }

    pub(super) fn key(&mut self, key: Key) -> bool {
        let Some(reading) = &self.reading else {
            return false;
        };
        if key == Key::Esc {
            self.toggle();
            return true;
        }
        reading.borrow_mut().key(key)
    }

    pub(super) fn button(&self, state: &TuiState, frame: &mut Frame, mut rect: Rect) {
        let label = if self.reading.is_some() {
            state.panel_hint("‹ Esc Back", "‹ Back")
        } else {
            state.panel_hint("d Details", "Details")
        };
        let width = unicode_width::UnicodeWidthStr::width(label) as u16;
        if rect.width >= width {
            rect.width = width;
            state.frame.borrow_mut().reader_confirmation = Arc::downgrade(&self.token);
            state.panel_item(frame, rect, Control::NoteDetails, label, false);
        }
    }

    pub(super) fn draw(&self, state: &TuiState, frame: &mut Frame, mut body: Rect) -> bool {
        let Some(reading) = &self.reading else {
            return false;
        };
        body.height -= 1;
        reading.borrow_mut().draw(frame, body, &self.doc);
        self.button(
            state,
            frame,
            Rect::new(body.x, body.bottom(), body.width, 1),
        );
        if body.width >= 22 && state.panel_shortcuts() {
            frame.render_widget(
                Line::styled("↑↓ scroll", Style::new().fg(color(surface::MUTED))),
                Rect::new(body.x + 12, body.bottom(), body.width - 12, 1),
            );
        }
        true
    }
}

impl super::Reader {
    pub(in crate::app::panel) fn showing_note_details(&self) -> bool {
        self.page
            .as_ref()
            .and_then(|page| page.note.as_ref())
            .is_some_and(|note| note.reading.is_some())
    }
}

impl TuiState {
    pub(in crate::app::panel) fn toggle_note_details(&mut self) {
        let panel = &mut self.panel;
        if panel.collapsed
            || panel.picker.is_some()
            || panel.changing_tabs()
            || panel.reader.editing()
            || !panel.active().is_some_and(|tab| tab.app == App::Notes)
        {
            return;
        }
        let Some(details) = panel
            .reader
            .page
            .as_mut()
            .and_then(|page| page.note.as_mut())
        else {
            return;
        };
        if self
            .frame
            .borrow()
            .reader_confirmation
            .upgrade()
            .is_some_and(|shown| Arc::ptr_eq(&shown, &details.token))
        {
            details.toggle();
            panel.focused = true;
        }
    }
}
