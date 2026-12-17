// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A terminal view of the rows a dedicated Sessions reader may display.
use crate::{
    TerminalGuard,
    scroll::ListOffset,
    ui::{color, shortcut_rows},
};
use crossterm::event::{
    self, Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    widgets::{Cell, Paragraph, Row, Table, TableState},
};
use std::{io, time::Duration};
use vapor_app_core::sessions_table::SessionField;
pub use vapor_app_core::sessions_table::SessionsTable;
use vapor_proto::{
    TaskState,
    session_views::{
        MAX_MEMBERS, PAGE_SIZE, SessionViewMode, SessionViewResult, SessionViewRow,
        SessionViewTarget,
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
    first: ListOffset,
    total: u16,
    offset: u16,
    message: &'static str,
    ready: bool,
    reopening: bool,
    page_edge: Option<(u16, bool)>,
    viewport: Rect,
}

impl SessionsPanel {
    fn clear(&mut self, message: &'static str) {
        self.rows.clear();
        self.table.select(None);
        self.first.set(0);
        self.total = 0;
        self.offset = 0;
        self.ready = false;
        self.viewport = Rect::default();
        self.message = message;
    }

    /// Apply the most recent authorized message from the scoped SDK.
    pub fn update(&mut self, frame: &str) {
        self.viewport = Rect::default();
        match serde_json::from_str(frame) {
            Ok(SessionViewResult::Snapshot {
                rows,
                total,
                offset,
                ..
            }) if usize::from(total) <= MAX_MEMBERS
                && (offset == 0 || offset < total)
                && rows.len() == usize::from(total.saturating_sub(offset)).min(PAGE_SIZE) =>
            {
                let edge = self
                    .page_edge
                    .take()
                    .filter(|(requested, _)| *requested == offset);
                let selected = self
                    .focus
                    .as_ref()
                    .and_then(|id| rows.iter().position(|r| &r.id == id))
                    .or_else(|| {
                        edge.filter(|_| !rows.is_empty())
                            .map(|(_, back)| if back { rows.len() - 1 } else { 0 })
                    });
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
                self.page_edge = None;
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
        self.select(next);
    }

    fn select(&mut self, next: usize) {
        if next >= self.rows.len() {
            return;
        }
        self.table.select(Some(next));
        self.focus = Some(self.rows[next].id.clone());
        self.message = "";
    }

    pub fn mouse(
        &mut self,
        event: MouseEvent,
        navigate: impl FnMut(SessionsNavigation) -> bool,
    ) -> bool {
        if !self.ready || !event.modifiers.is_empty() {
            return false;
        }
        if let Some(key) = crate::scroll::wheel(event) {
            let visible = usize::from(self.viewport.height);
            if visible > 0 && self.rows.len() > visible {
                // Before the first selection, wheel from the top painted row.
                if self.table.selected().is_none() {
                    self.select(self.table.offset());
                }
                self.first.step(key, self.rows.len(), visible);
            }
            self.key(key, navigate);
            return true;
        }
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.viewport.contains((event.column, event.row).into())
        {
            self.select(self.table.offset() + usize::from(event.row - self.viewport.y));
            return true;
        }
        false
    }

    fn save(&mut self) {
        if let Some(row) = self.table.selected().and_then(|i| self.rows.get(i)) {
            self.saved = Some((row.id.clone(), row.revision.clone()));
            self.message = "Row saved in this view.";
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
        let edge = match &control {
            SessionsNavigation::Page(offset) => Some((*offset, *offset < self.offset)),
            _ => None,
        };
        if send(control) {
            self.page_edge = edge;
            self.reopening = reopening;
            self.clear("Loading sessions…");
        } else {
            self.message = "Could not load. Try again.";
        }
    }

    fn can_page_down(&self) -> bool {
        usize::from(self.offset) + PAGE_SIZE < usize::from(self.total)
    }

    /// Apply one reader command. Navigation requests carry only a page or an exact saved revision.
    pub fn key(
        &mut self,
        key: KeyCode,
        mut navigate: impl FnMut(SessionsNavigation) -> bool,
    ) -> bool {
        match key {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(self.rows.len().saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j')
                if self.can_page_down()
                    && self
                        .table
                        .selected()
                        .is_some_and(|i| i + 1 == self.rows.len()) =>
            {
                self.navigate(
                    SessionsNavigation::Page(self.offset + PAGE_SIZE as u16),
                    &mut navigate,
                );
            }
            KeyCode::Up | KeyCode::Char('k')
                if self.offset > 0 && self.table.selected() == Some(0) =>
            {
                self.navigate(
                    SessionsNavigation::Page(self.offset.saturating_sub(PAGE_SIZE as u16)),
                    &mut navigate,
                );
            }
            KeyCode::Down | KeyCode::Char('j') => self.step(true),
            KeyCode::Up | KeyCode::Char('k') => self.step(false),
            KeyCode::Char('s') => self.save(),
            KeyCode::Char('r') if self.ready => {
                if let Some((id, revision)) = self.saved.clone() {
                    self.navigate(
                        SessionsNavigation::Locate(SessionViewTarget { id, revision }),
                        &mut navigate,
                    );
                }
            }
            KeyCode::PageDown if self.can_page_down() => {
                self.navigate(
                    SessionsNavigation::Page(self.offset + PAGE_SIZE as u16),
                    &mut navigate,
                );
            }
            KeyCode::PageUp if self.offset > 0 => {
                self.navigate(
                    SessionsNavigation::Page(self.offset.saturating_sub(PAGE_SIZE as u16)),
                    &mut navigate,
                );
            }
            KeyCode::PageUp | KeyCode::PageDown if self.ready && !self.viewport.is_empty() => {
                let visible = usize::from(self.viewport.height);
                if let Some(next) = crate::scroll::position(
                    key,
                    self.table.selected().unwrap_or(self.table.offset()),
                    self.rows.len().saturating_sub(1),
                    visible,
                ) {
                    self.first.step(key, self.rows.len(), visible);
                    self.select(next);
                }
            }
            _ => {}
        }
        false
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, layout: &SessionsTable) {
        let mut actions = vec!["q Close"];
        if !self.rows.is_empty() {
            actions.push("↑↓ Select");
        }
        if self.table.selected().is_some() {
            actions.push("s Save");
        }
        if self.ready && self.saved.is_some() {
            actions.push("r Reopen");
        }
        if self.offset > 0 {
            actions.push("PgUp previous");
        }
        if self.can_page_down() {
            actions.push("PgDn next");
        }
        let hints = shortcut_rows(frame.area(), &actions);
        let [title, body, message, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(hints.len() as u16),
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
        frame.render_widget(Paragraph::new(hints), controls);
        if self.rows.is_empty() {
            frame.render_widget(Paragraph::new(self.message), body.union(message));
            return;
        }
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
        self.viewport = Rect::new(
            body.x,
            body.y.saturating_add(1),
            body.width,
            body.height.saturating_sub(1),
        );
        *self.table.offset_mut() = self.first.reveal(
            self.table.selected().unwrap_or(0),
            self.rows.len(),
            self.viewport.height.into(),
        );
        frame.render_stateful_widget(table, body, &mut self.table);
        frame.render_widget(Paragraph::new(self.message), message);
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
            Event::Resize(..) | Event::FocusGained => redraw = true,
            Event::Mouse(mouse) => redraw |= state.mouse(mouse, &mut navigate),
            Event::Key(key) if crate::scroll::navigable_event(key) => {
                if (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
                    || state.key(key.code, &mut navigate)
                {
                    break;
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
    fn wheel_and_page_move_the_first_painted_row_and_keep_clicks_aligned() {
        let mut view = SessionsPanel::default();
        let rows = (0..40)
            .map(|i| {
                let name = format!("Task {i:02}");
                row(&name, &name, "v1")
            })
            .collect();
        update(&mut view, rows);
        let layout = SessionsTable::shipped();
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(54, 12)).unwrap();
        let mut paint = |view: &mut SessionsPanel, first: usize| {
            terminal.draw(|f| view.draw(f, &layout)).unwrap();
            let line: String = (0..view.viewport.width)
                .map(|x| terminal.backend().buffer()[(x, view.viewport.y)].symbol())
                .collect();
            assert!(line.contains(&format!("Task {first:02}")), "{line}");
        };
        paint(&mut view, 0);
        let mouse = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 2,
            row: view.viewport.y,
            modifiers: KeyModifiers::NONE,
        };
        view.mouse(mouse, |_| unreachable!());
        paint(&mut view, 1);
        view.key(KeyCode::Down, |_| unreachable!());
        paint(&mut view, 1);
        assert_eq!(view.table.selected(), Some(2));
        view.mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                ..mouse
            },
            |_| unreachable!(),
        );
        assert_eq!(view.table.selected(), Some(1));
        view.key(KeyCode::Home, |_| unreachable!());
        paint(&mut view, 0);
        let step = usize::from(view.viewport.height - 1);
        view.key(KeyCode::PageDown, |_| unreachable!());
        paint(&mut view, step);
        view.key(KeyCode::PageUp, |_| unreachable!());
        paint(&mut view, 0);
        view.key(KeyCode::End, |_| unreachable!());
        paint(&mut view, 40 - (step + 1));
        terminal.backend_mut().resize(54, 22);
        terminal.draw(|f| view.draw(f, &layout)).unwrap();
        assert_eq!(view.table.selected(), Some(39));
        assert_eq!(view.table.offset() + usize::from(view.viewport.height), 40);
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

    #[test]
    fn failed_navigation_retains_the_authorized_page_and_reports_retry() {
        let mut view = SessionsPanel::default();
        update(&mut view, vec![row("one", "First", "r1")]);
        view.navigate(SessionsNavigation::Page(50), &mut |_| false);
        assert!(view.ready && view.rows.len() == 1);
        assert!(view.message.contains("Try again"));
    }

    #[test]
    fn an_impossible_page_range_cannot_paint_a_row_or_wrap_its_counter() {
        let mut view = SessionsPanel::default();
        let value = SessionViewResult::Snapshot {
            cursor: "fixture".into(),
            previous: None,
            offset: u16::MAX,
            total: u16::MAX,
            rows: vec![row("one", "Outside range", "r1")],
            reset: false,
        };
        view.update(&serde_json::to_string(&value).unwrap());
        assert!(!view.ready && view.rows.is_empty());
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
