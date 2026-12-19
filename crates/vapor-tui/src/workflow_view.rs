// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Explore a pinned public workflow offline and scrub its published examples.
use crate::{
    TerminalGuard,
    scroll::ListOffset,
    ui::{color, shortcut_rows},
};
use crossterm::event::{self, Event, KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Wrap},
};
use std::{cell::Cell, io, time::Duration};
pub use vapor_app_core::workflow_preview::catalog;
use vapor_app_core::workflow_preview::{Example, Selection, Workflow};
use vapor_proto::surface;

#[derive(Clone, Debug)]
pub struct WorkflowPanel {
    workflow: &'static Workflow,
    focus: usize,
    history: Vec<usize>,
    example: Option<usize>,
    position: usize,
    offset: u16,
    last_offset: Cell<u16>,
    first_step: ListOffset,
    side: Cell<(Rect, usize)>,
    visible: Cell<u16>,
}

impl WorkflowPanel {
    pub fn from_link(link: &str) -> Option<Self> {
        let selection = Selection::open(link)?;
        Some(Self {
            workflow: selection.workflow,
            focus: selection.index,
            history: vec![],
            example: None,
            position: 0,
            offset: 0,
            last_offset: Cell::new(0),
            first_step: ListOffset::default(),
            side: Cell::default(),
            visible: Cell::default(),
        })
    }

    fn example(&self) -> Option<&Example> {
        self.example.and_then(|i| self.workflow.examples.get(i))
    }

    pub fn lines(&self) -> Vec<String> {
        let node = &self.workflow.steps[self.focus];
        let mut lines = vec![format!("{} · {}", self.workflow.title, node.label.clone())];
        if let Some(example) = self.example() {
            lines.push(format!(
                "Published example · {} · {}/{}",
                example.id,
                self.position,
                example.observations.len()
            ));
            lines.push(format!(
                "{} · {}",
                node.label,
                example
                    .state(&node.id, self.position)
                    .unwrap_or("unobserved")
            ));
        }
        for (label, value) in &node.details {
            lines.push(format!("{label}: {value}"));
        }
        if let Some(link) = self.workflow.link(self.focus) {
            lines.push(link);
        }
        lines
    }

    fn select(&mut self, index: usize) {
        if index == self.focus || index >= self.workflow.steps.len() {
            return;
        }
        if self.history.len() == 64 {
            self.history.remove(0);
        }
        self.history.push(self.focus);
        self.focus = index;
        self.offset = 0;
    }

    fn scroll(&mut self, key: KeyCode) {
        let last = self.last_offset.get();
        if let Some(next) = crate::scroll::position(
            key,
            self.offset.min(last).into(),
            last.into(),
            self.visible.get().into(),
        ) {
            self.offset = next as u16;
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) {
        if !event.modifiers.is_empty() {
            return;
        }
        let (side, first) = self.side.get();
        let on_step = side.contains((event.column, event.row).into());
        if let Some(key) = crate::scroll::wheel(event) {
            if on_step || self.last_offset.get() == 0 {
                if !side.is_empty() {
                    self.first_step
                        .step(key, self.workflow.steps.len(), side.height.into());
                }
                self.key(key);
            } else {
                self.scroll(key);
            }
        } else if on_step && event.kind == MouseEventKind::Down(MouseButton::Left) {
            self.select(first + usize::from(event.row - side.y));
        }
    }

    /// Returns true when the person leaves this view. This panel has no host action channel.
    pub fn key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Char('q') => return true,
            KeyCode::Esc | KeyCode::Backspace => match self.history.pop() {
                Some(index) => {
                    self.focus = index;
                    self.offset = 0;
                }
                None => return true,
            },
            KeyCode::Up | KeyCode::Char('k') => self.select(self.focus.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.select(self.focus + 1),
            _ if crate::scroll::page_key(key) => self.scroll(key),
            KeyCode::Tab => {
                self.example = match self.example {
                    None if !self.workflow.examples.is_empty() => Some(0),
                    Some(i) if i + 1 < self.workflow.examples.len() => Some(i + 1),
                    _ => None,
                };
                self.position = 0;
                self.offset = 0;
            }
            KeyCode::Left | KeyCode::Char('[') => self.position = self.position.saturating_sub(1),
            KeyCode::Right | KeyCode::Char(']') => {
                if let Some(example) = self.example() {
                    self.position = (self.position + 1).min(example.observations.len());
                }
            }
            _ => {}
        }
        false
    }

    pub fn draw(&self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let [side, details] = if area.width >= 64 {
            Layout::horizontal([Constraint::Percentage(32), Constraint::Fill(1)]).areas(area)
        } else {
            [Rect::default(), area]
        };
        let mut items = self.lines();
        items[0].clone_from(&self.workflow.steps[self.focus].label);
        let detail = Paragraph::new(items.into_iter().map(Line::from).collect::<Vec<_>>())
            .wrap(Wrap { trim: true });
        let content_height = detail.line_count(details.width);
        let mut actions = vec!["q Close", "↑↓ step"];
        if !self.workflow.examples.is_empty() {
            actions.push("Tab example");
        }
        if self.example.is_some() {
            actions.push("←→ scrub");
        }
        actions.push("Esc back");
        let mut hints = shortcut_rows(area, &actions);
        if content_height + hints.len() + 1 > usize::from(area.height) {
            actions.push("PgUp/PgDn scroll");
            hints = shortcut_rows(area, &actions);
        }
        let [heading, body, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(hints.len() as u16),
        ])
        .areas(area);
        let ink = Style::new().fg(color(surface::PAPER));
        frame.render_widget(
            Paragraph::new(self.workflow.title.as_str()).style(ink.add_modifier(Modifier::BOLD)),
            heading,
        );
        self.side.set(Default::default());
        self.visible.set(body.height);
        if !side.is_empty() {
            let side = side.intersection(body);
            let visible = usize::from(side.height);
            let top = self
                .first_step
                .reveal(self.focus, self.workflow.steps.len(), visible);
            let rows: Vec<_> = self
                .workflow
                .steps
                .iter()
                .enumerate()
                .skip(top)
                .take(visible)
                .map(|(i, s)| {
                    let style = if i == self.focus {
                        ink.bg(color(surface::SELECTION))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        ink
                    };
                    Line::styled(s.label.as_str(), style)
                })
                .collect();
            self.side.set((side, top));
            frame.render_widget(Paragraph::new(rows), side);
        }
        let last = content_height.saturating_sub(usize::from(body.height));
        self.last_offset
            .set(u16::try_from(last).unwrap_or(u16::MAX));
        let offset = self.offset.min(self.last_offset.get());
        frame.render_widget(detail.scroll((offset, 0)), details.intersection(body));
        frame.render_widget(Paragraph::new(hints), controls);
    }
}

pub fn run(panel: WorkflowPanel) -> io::Result<()> {
    crate::ExitSignals::run(|signals| read_panel(panel, signals))
}

fn read_panel(mut panel: WorkflowPanel, signals: &crate::ExitSignals) -> io::Result<()> {
    let guard = TerminalGuard::enter()?;
    let no_color = crate::graphics::no_color();
    let mut screen = crate::Screen::open()?;
    let terminal = &mut screen.0;
    loop {
        terminal.draw(|frame| {
            panel.draw(frame);
            crate::ui::finish_frame(frame, no_color);
        })?;
        loop {
            if signals.received().is_some() {
                return Ok(());
            }
            if guard.poll(Duration::from_millis(250))? {
                break;
            }
        }
        match event::read()? {
            Event::Key(event) if crate::scroll::navigable_event(event) && panel.key(event.code) => {
                return Ok(());
            }
            Event::Mouse(mouse) => panel.mouse(mouse),
            _ => {}
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LinkedWorkflows {
    references: Vec<String>,
    focus: usize,
    inspecting: bool,
    panel: Option<WorkflowPanel>,
    first_link: ListOffset,
    list: Cell<(Rect, usize)>,
}

impl LinkedWorkflows {
    pub fn new(references: Vec<String>) -> Option<Self> {
        if references.is_empty() {
            return None;
        }
        let single = references.len() == 1;
        let mut view = Self {
            references,
            focus: 0,
            inspecting: false,
            panel: None,
            first_link: ListOffset::default(),
            list: Cell::default(),
        };
        if single {
            view.open();
        }
        Some(view)
    }

    fn open(&mut self) {
        self.list.set(Default::default());
        self.panel = WorkflowPanel::from_link(&self.references[self.focus]);
        self.inspecting = true;
    }

    pub fn mouse(&mut self, event: MouseEvent) {
        if !event.modifiers.is_empty() {
            return;
        }
        if self.inspecting {
            if let Some(panel) = &mut self.panel {
                panel.mouse(event);
            }
        } else if let Some(key) = crate::scroll::wheel(event) {
            self.move_link(key, true);
        } else if event.kind == MouseEventKind::Down(MouseButton::Left) {
            let (body, first) = self.list.get();
            if body.contains((event.column, event.row).into()) {
                let row = first + usize::from(event.row - body.y);
                if row < self.references.len() {
                    self.focus = row;
                    self.open();
                }
            }
        }
    }

    fn move_link(&mut self, key: KeyCode, scroll: bool) {
        let visible = usize::from(self.list.get().0.height);
        let count = self.references.len();
        if let Some(next) = crate::scroll::position(key, self.focus, count - 1, visible) {
            if scroll {
                self.first_link.step(key, count, visible);
            }
            self.focus = next;
        }
    }

    pub fn key(&mut self, key: KeyCode) -> bool {
        if key == KeyCode::Char('q') {
            return true;
        }
        if self.inspecting {
            let close = match &mut self.panel {
                Some(panel) => panel.key(key),
                None => matches!(key, KeyCode::Esc | KeyCode::Backspace),
            };
            if close && self.references.len() != 1 {
                self.inspecting = false;
                self.panel = None;
                return false;
            }
            return close;
        }
        match key {
            KeyCode::Esc | KeyCode::Backspace => return true,
            KeyCode::Enter => self.open(),
            _ => self.move_link(key, crate::scroll::page_key(key)),
        }
        false
    }

    pub fn still_listed(&self, links: &[String]) -> bool {
        self.references == links
    }

    pub fn draw(&self, frame: &mut Frame<'_>) {
        if let Some(panel) = &self.panel {
            return panel.draw(frame);
        }
        let actions: &[&str] = if self.inspecting {
            &["Esc back", "q Close"]
        } else {
            &["Enter open", "Esc back", "↑↓ select"]
        };
        let hints = shortcut_rows(frame.area(), actions);
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(hints.len() as u16),
        ])
        .areas(frame.area());
        frame.render_widget(
            Paragraph::new("Workflow links").style(
                Style::new()
                    .fg(color(surface::PAPER))
                    .add_modifier(Modifier::BOLD),
            ),
            head,
        );
        if self.inspecting {
            frame.render_widget(
                Paragraph::new("This workflow revision or step is unavailable.")
                    .wrap(Wrap { trim: false }),
                body,
            );
        } else {
            let visible = usize::from(body.height);
            let top = self
                .first_link
                .reveal(self.focus, self.references.len(), visible);
            let rows: Vec<_> = self
                .references
                .iter()
                .enumerate()
                .skip(top)
                .take(visible)
                .map(|(i, link)| {
                    let label = Selection::open(link)
                        .map(|s| {
                            format!("{} · {}", s.workflow.title, s.workflow.steps[s.index].label)
                        })
                        .unwrap_or_else(|| "Unavailable revision or step".to_owned());
                    let style = if self.focus == i {
                        Style::new().bg(color(surface::SELECTION))
                    } else {
                        Style::new()
                    };
                    Line::styled(label, style)
                })
                .collect();
            self.list.set((body, top));
            frame.render_widget(Paragraph::new(rows), body);
        }
        frame.render_widget(Paragraph::new(hints), foot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    fn review() -> &'static Workflow {
        catalog()
            .iter()
            .find(|w| w.slug == "review-a-change")
            .unwrap()
    }

    #[test]
    fn linked_workflows_page_and_wheel_then_open_the_painted_link() {
        let w = review();
        let links = (0..20)
            .map(|i| w.link(i % w.steps.len()).unwrap())
            .collect();
        let mut view = LinkedWorkflows::new(links).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(90, 6)).unwrap();
        terminal.draw(|f| view.draw(f)).unwrap();
        let body = view.list.get().0;
        let step = usize::from(body.height - 1);
        view.key(KeyCode::PageDown);
        terminal.draw(|f| view.draw(f)).unwrap();
        assert_eq!((view.list.get().1, view.focus), (step, step));
        let line: String = (0..body.width)
            .map(|x| terminal.backend().buffer()[(x, body.y)].symbol())
            .collect();
        assert!(
            line.contains(&w.steps[step % w.steps.len()].label),
            "{line}"
        );
        view.mouse(mouse(MouseEventKind::ScrollUp, 1, body.y));
        terminal.draw(|f| view.draw(f)).unwrap();
        assert_eq!((view.list.get().1, view.focus), (step - 1, step - 1));
        view.key(KeyCode::Down);
        terminal.draw(|f| view.draw(f)).unwrap();
        assert_eq!((view.list.get().1, view.focus), (step - 1, step));
        view.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, body.y));
        assert_eq!(
            view.panel.as_ref().unwrap().focus,
            (step - 1) % w.steps.len()
        );
        terminal.draw(|f| view.draw(f)).unwrap();
        assert!(!view.key(KeyCode::Esc));
        terminal.draw(|f| view.draw(f)).unwrap();
        assert_eq!((view.list.get().1, view.focus), (step - 1, step - 1));
        terminal.backend_mut().resize(90, 24);
        terminal.draw(|f| view.draw(f)).unwrap();
        assert_eq!((view.list.get().1, view.focus), (0, step - 1));
    }

    #[test]
    fn workflow_step_wheel_and_detail_scroll_are_independent() {
        let w = review();
        let mut view = WorkflowPanel::from_link(&w.link(0).unwrap()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(84, 5)).unwrap();
        terminal.draw(|f| view.draw(f)).unwrap();
        let side = view.side.get().0;
        assert!((2..w.steps.len()).contains(&usize::from(side.height)));
        view.mouse(mouse(MouseEventKind::ScrollDown, 1, side.y));
        terminal.draw(|f| view.draw(f)).unwrap();
        assert_eq!((view.side.get().1, view.focus), (1, 1));
        view.mouse(mouse(MouseEventKind::ScrollDown, side.right(), side.y));
        assert_eq!(view.offset, 1);
        view.key(KeyCode::PageDown);
        terminal.draw(|f| view.draw(f)).unwrap();
        assert!(view.offset > 1);
        assert_eq!((view.side.get().1, view.focus), (1, 1));
        view.mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            1,
            side.y + 1,
        ));
        assert_eq!((view.focus, view.offset), (2, 0));
        assert!(!view.key(KeyCode::Esc));
        terminal.backend_mut().resize(32, 8);
        terminal.draw(|f| view.draw(f)).unwrap();
        assert!(view.side.get().0.is_empty());
        view.mouse(mouse(MouseEventKind::ScrollDown, 1, side.y));
        assert_eq!((view.focus, view.offset), (1, 1));
        terminal.backend_mut().resize(84, 5);
        terminal.draw(|f| view.draw(f)).unwrap();
        assert_eq!((view.side.get().1, view.focus), (1, 1));
    }

    #[test]
    fn joins_and_example_time_are_readable_and_reversible() {
        let w = review();
        let mut panel = WorkflowPanel::from_link(&w.link(3).unwrap()).unwrap();
        let text = panel.lines().join("\n");
        assert!(
            text.contains("Test succeeds")
                && text.contains("Review succeeds")
                && text.contains("Skip this step")
        );
        for key in [KeyCode::Tab, KeyCode::Tab, KeyCode::Right, KeyCode::Right] {
            assert!(!panel.key(key));
        }
        assert!(
            panel
                .lines()
                .iter()
                .any(|s| s.contains("Summarize · skipped"))
        );
        panel.key(KeyCode::Up);
        assert!(!panel.key(KeyCode::Esc));
        assert_eq!(panel.focus, 3);
        let mut terminal = Terminal::new(TestBackend::new(32, 9)).unwrap();
        terminal.draw(|f| panel.draw(f)).unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .any(|c| c.symbol() == "S")
        );
    }
}
