// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A terminal view of the rows a dedicated Sessions reader may display.
use crate::{TerminalGuard, ui::color};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    widgets::{Cell, Paragraph, Row, Table, TableState},
};
use std::{io, time::Duration};
use vapor_app_core::sessions_table::SessionField;
pub use vapor_app_core::sessions_table::SessionsTable;
use vapor_proto::{
    TaskState,
    session_views::{
        PAGE_SIZE, SessionViewMode, SessionViewResult, SessionViewRow, SessionViewTarget,
    },
    surface,
};

pub enum SessionsNavigation {
    Page(u16),
    Locate(SessionViewTarget),
}

#[derive(Default)]
pub struct SessionsPanel {
    rows: Vec<SessionViewRow>,
    focus: Option<String>,
    saved: Option<(String, String)>,
    table: TableState,
    total: u16,
    offset: u16,
    message: &'static str,
    ready: bool,
    reopening: bool,
}

impl SessionsPanel {
    fn clear(&mut self, message: &'static str) {
        self.rows.clear();
        self.table.select(None);
        self.total = 0;
        self.offset = 0;
        self.ready = false;
        self.message = message;
    }

    /// Apply the most recent authorized message from the scoped SDK.
    pub fn update(&mut self, frame: &str) {
        match serde_json::from_str(frame) {
            Ok(SessionViewResult::Snapshot {
                rows,
                total,
                offset,
                ..
            }) => {
                let selected = self
                    .focus
                    .as_ref()
                    .and_then(|id| rows.iter().position(|r| &r.id == id));
                self.table.select(selected);
                self.focus = selected.map(|i| rows[i].id.clone());
                self.rows = rows;
                self.total = total;
                self.offset = offset;
                self.ready = true;
                self.message = if total == 0 {
                    "No reviewed sessions."
                } else {
                    ""
                };
                if std::mem::take(&mut self.reopening) {
                    self.reopen();
                }
            }
            Err(_) if frame == r#"{"kind":"loading"}"# => self.clear("Loading sessions…"),
            Err(_) if frame == r#"{"kind":"offline"}"# => self.clear("Reconnecting…"),
            _ => {
                self.saved = None;
                self.focus = None;
                self.reopening = false;
                self.clear("Sessions view unavailable.");
            }
        }
    }

    fn step(&mut self, down: bool) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let next = match self.table.selected() {
            Some(i) if down => i.saturating_add(1).min(last),
            Some(i) => i.saturating_sub(1),
            None if down => 0,
            None => last,
        };
        self.table.select(Some(next));
        self.focus = Some(self.rows[next].id.clone());
        self.message = "";
    }

    fn save(&mut self) {
        if let Some(row) = self.table.selected().and_then(|i| self.rows.get(i)) {
            self.saved = Some((row.id.clone(), row.revision.clone()));
            self.message = "Row reference saved in this view.";
        }
    }

    fn reopen(&mut self) {
        let index = self.saved.as_ref().and_then(|(id, revision)| {
            self.rows
                .iter()
                .position(|r| &r.id == id && &r.revision == revision)
        });
        self.table.select(index);
        self.focus = index.map(|i| self.rows[i].id.clone());
        self.message = if index.is_some() {
            "Saved row selected."
        } else {
            "Row unavailable."
        };
    }

    fn navigate(
        &mut self,
        control: SessionsNavigation,
        send: &mut impl FnMut(SessionsNavigation) -> bool,
    ) {
        let reopening = matches!(control, SessionsNavigation::Locate(_));
        if send(control) {
            self.reopening = reopening;
            self.clear("Loading sessions…");
        }
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, layout: &SessionsTable) {
        let [title, body, message, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let heading = if self.ready && self.total > 0 {
            format!(
                "{}   {}–{} of {}",
                layout.title,
                self.offset + 1,
                usize::from(self.offset) + self.rows.len(),
                self.total
            )
        } else {
            layout.title.clone()
        };
        frame.render_widget(
            Paragraph::new(heading).style(
                Style::new()
                    .fg(color(surface::PAPER))
                    .add_modifier(Modifier::BOLD),
            ),
            title,
        );
        let capacity = if body.width < 28 {
            1
        } else {
            (body.width / 20).max(2) as usize
        };
        let columns = &layout.columns[..capacity.min(layout.columns.len())];
        let widths = columns.iter().map(|column| {
            Constraint::Fill(if column.field == SessionField::Name {
                2
            } else {
                1
            })
        });
        let headings = columns.iter().map(|column| column.label.as_str());
        let rows = self.rows.iter().map(|r| {
            let state = match r.status {
                TaskState::Launching => "Launching",
                TaskState::Working => "Working",
                TaskState::Waiting => "Waiting",
                TaskState::Idle => "Ready",
                TaskState::Exited => "Exited",
                TaskState::Failed => "Failed",
            };
            let status = if r.mode == SessionViewMode::Saved {
                format!("{state} · Saved")
            } else {
                state.into()
            };
            let cells = columns.iter().map(|column| match column.field {
                SessionField::Name => Cell::from(r.name.as_str()),
                SessionField::Status => Cell::from(status.clone()),
                SessionField::Project => Cell::from(r.project.as_deref().unwrap_or("")),
            });
            Row::new(cells)
        });
        let table = Table::new(rows, widths)
            .header(Row::new(headings).style(Style::new().fg(color(surface::MUTED))))
            .row_highlight_style(
                Style::new()
                    .bg(color(surface::SELECTION))
                    .fg(color(surface::PAPER)),
            )
            .highlight_symbol("› ");
        frame.render_stateful_widget(table, body, &mut self.table);
        frame.render_widget(Paragraph::new(self.message), message);
        let keys = if controls.width >= 64 {
            "↑↓ Select   s Save row   r Reopen   PgUp/PgDn Page   q Close"
        } else {
            "↑↓ Select  s Save  r Reopen  q Close"
        };
        frame.render_widget(
            Paragraph::new(keys).style(Style::new().fg(color(surface::MUTED))),
            controls,
        );
    }
}

/// Draw a scoped reader. Only the caller's admitted pages reach this terminal.
pub fn run(
    layout: &SessionsTable,
    mut update: impl FnMut() -> Option<String>,
    mut navigate: impl FnMut(SessionsNavigation) -> bool,
) -> io::Result<i32> {
    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut state = SessionsPanel {
        message: "Loading sessions…",
        ..Default::default()
    };
    let mut redraw = true;
    loop {
        if let Some(frame) = update() {
            state.update(&frame);
            redraw = true;
        }
        if redraw {
            terminal.draw(|frame| state.draw(frame, layout))?;
            redraw = false;
        }
        if !event::poll(Duration::from_millis(70))? {
            continue;
        }
        match event::read()? {
            Event::Resize(..) => redraw = true,
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => break,
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                    KeyCode::Down | KeyCode::Char('j') => state.step(true),
                    KeyCode::Up | KeyCode::Char('k') => state.step(false),
                    KeyCode::Char('s') => state.save(),
                    KeyCode::Char('r') if state.ready => {
                        if let Some((id, revision)) = state.saved.clone() {
                            state.navigate(
                                SessionsNavigation::Locate(SessionViewTarget { id, revision }),
                                &mut navigate,
                            );
                        }
                    }
                    KeyCode::PageDown if state.offset + (PAGE_SIZE as u16) < state.total => {
                        state.navigate(
                            SessionsNavigation::Page(state.offset + PAGE_SIZE as u16),
                            &mut navigate,
                        );
                    }
                    KeyCode::PageUp if state.offset > 0 => {
                        state.navigate(
                            SessionsNavigation::Page(state.offset.saturating_sub(PAGE_SIZE as u16)),
                            &mut navigate,
                        );
                    }
                    _ => continue,
                }
                redraw = true;
            }
            _ => {}
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: &str, name: &str, rev: &str) -> SessionViewRow {
        SessionViewRow {
            id: id.into(),
            name: name.into(),
            revision: rev.into(),
            project: None,
            status: TaskState::Working,
            mode: SessionViewMode::Live,
        }
    }
    fn update(state: &mut SessionsPanel, rows: Vec<SessionViewRow>) {
        let value = SessionViewResult::Snapshot {
            cursor: "fixture".into(),
            previous: None,
            offset: 0,
            total: rows.len() as u16,
            rows,
            reset: false,
        };
        state.update(&serde_json::to_string(&value).unwrap());
    }
    #[test]
    fn reopen_after_reorder_uses_the_record_and_its_source_revision() {
        let a = row("a", "Alpha", "v1");
        let b = row("b", "Beta", "v2");
        let mut view = SessionsPanel::default();
        update(&mut view, vec![a.clone(), b.clone()]);
        view.step(true);
        view.save();
        view.update(r#"{"kind":"offline"}"#);
        assert!(view.rows.is_empty());
        update(&mut view, vec![b.clone(), a.clone()]);
        view.reopen();
        assert_eq!(view.table.selected(), Some(1));
        update(&mut view, vec![b.clone(), row("a", "Changed", "v3")]);
        view.reopen();
        assert_eq!(view.table.selected(), None);
        update(&mut view, vec![b]);
        view.reopen();
        assert_eq!(view.message, "Row unavailable.");
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(30, 8)).unwrap();
        terminal
            .draw(|f| view.draw(f, &SessionsTable::shipped()))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(text.contains("Beta") && !text.contains("Changed") && !text.contains("Alpha"));
    }
    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(32))]
        #[test]
        fn focus_and_withdrawal_survive_navigation_and_resize(
            controls in proptest::collection::vec(0u8..7, 1..24),
            width in 1u16..95, height in 1u16..18
        ) {
            let mut view = SessionsPanel::default();
            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            let layout = SessionsTable::shipped();
            for control in controls {
                match control {
                    0 => update(&mut view, vec![row("a","Canary","v1"), row("b","Birch","v2")]),
                    1 => view.step(true),
                    2 => view.step(false),
                    3 => view.save(),
                    4 => view.reopen(),
                    5 => view.update(r#"{"kind":"unavailable"}"#),
                    _ => view.update(r#"{"kind":"offline"}"#),
                }
                terminal.draw(|f| view.draw(f, &layout)).unwrap();
                if !view.ready {
                    proptest::prop_assert!(view.rows.is_empty() && view.table.selected().is_none());
                    let text:String = terminal.backend().buffer().content.iter().map(|c|c.symbol()).collect();
                    proptest::prop_assert!(!text.contains("Canary") && !text.contains("Birch"));
                }
            }
        }
    }
}
