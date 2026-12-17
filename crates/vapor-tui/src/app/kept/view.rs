// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Key, Origin, Request, Review, Step, TuiState, WidgetId};
use crate::{
    document::row_starts,
    ui::{color, shortcut_rows_with_targets},
    wrapped::Wrapped,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::Paragraph,
};
use vapor_proto::surface;

type Actions = Vec<(&'static str, Key)>;

impl Review {
    pub(crate) fn draw(&self, frame: &mut Frame, state: &TuiState) {
        let [title, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .areas(frame.area());
        if body.is_empty() {
            return;
        }
        let mut actions = Vec::new();
        let current = self.current(state);
        let caption = match self.step {
            Step::Saved(_) => "Mission kept",
            Step::Queued(_) => "Prompt queued",
            Step::Sending(..) => "Waiting for the host…",
            Step::Unknown(_) => "No confirmation",
            Step::Review(Request::Keep(..)) => "Keep this session?",
            Step::Review(_) => "Send to this Mission?",
            Step::Refused(_) | Step::Blocked(_) => "Review the request",
            _ => "Kept Missions",
        };
        frame.render_widget(
            Line::styled(
                caption,
                Style::new()
                    .fg(color(surface::ACCENT))
                    .add_modifier(Modifier::BOLD),
            ),
            title,
        );
        self.visible.set(usize::from(body.height));
        if !matches!(self.step, Step::Sending(..)) {
            actions.push(("Esc back", Key::Esc));
        }
        if matches!(self.step, Step::Choose) && current {
            self.picker(state, frame, body, &mut actions);
        } else {
            self.message(current, frame, body, &mut actions);
        }
        let labels = actions.iter().map(|a| a.0).collect::<Vec<_>>();
        let help =
            shortcut_rows_with_targets(footer.width, footer.height, &labels, |i, mut hit| {
                hit.x += footer.x;
                hit.y += footer.y;
                state.record(hit, WidgetId::MissionKey(actions[i].1));
            });
        frame.render_widget(Paragraph::new(help), footer);
    }

    fn picker(&self, state: &TuiState, frame: &mut Frame, area: Rect, actions: &mut Actions) {
        let rows = &self.options.missions;
        if rows.is_empty() {
            frame.render_widget(
                Paragraph::new(if self.pages.is_empty() {
                    "No kept Missions here.\nOpen a live session.\nUse F8 Keep Mission."
                } else {
                    "No kept Missions here."
                }),
                area,
            );
        } else {
            // Two Missions can have the same title. Keep the selected project
            // and full address visible even while moving through a long page.
            let selected = &rows[self.selection];
            if area.height >= 5 {
                self.visible.set(usize::from(area.height - 3));
                let project = selected.project.as_deref().unwrap_or("No project set");
                let detail = Rect::new(area.x, area.bottom() - 2, area.width, 2);
                frame.render_widget(
                    Paragraph::new(format!("{project}\n{}", selected.id))
                        .style(Style::new().fg(color(surface::MUTED))),
                    detail,
                );
            }
            let first = self
                .scroll
                .reveal(self.selection, rows.len(), self.visible.get());
            for (i, m) in rows.iter().enumerate().skip(first).take(self.visible.get()) {
                let y = area.y + (i - first) as u16;
                let hit = Rect::new(area.x, y, area.width, 1);
                let status = if m.can_prompt {
                    ""
                } else if m.status == "paused" {
                    "paused · "
                } else {
                    "unavailable · "
                };
                let (marker, style) = if self.selection == i {
                    (
                        "› ",
                        Style::new()
                            .bg(color(surface::SELECTION))
                            .fg(color(surface::PAPER)),
                    )
                } else {
                    (
                        "  ",
                        Style::new().fg(color(if m.can_prompt {
                            surface::PAPER
                        } else {
                            surface::MUTED
                        })),
                    )
                };
                frame.render_widget(
                    Paragraph::new(format!("{marker}{status}{}", m.title)).style(style),
                    hit,
                );
                if m.can_prompt {
                    state.record(hit, WidgetId::KeptChoice(i));
                }
            }
            if selected.can_prompt {
                actions.insert(0, ("Enter review", Key::Enter));
            }
            actions.push(("↑↓ move", Key::Down));
        }
        if !self.pages.is_empty() {
            actions.push(("[ previous", Key::Char('[')));
        }
        if self.options.next.is_some() {
            actions.push(("] next", Key::Char(']')));
        }
        actions.push(("r refresh", Key::Char('r')));
    }

    fn message(&self, current: bool, frame: &mut Frame, body: Rect, actions: &mut Actions) {
        let mut show_prompt = false;
        let text = match &self.step {
            Step::Loading(_) => "Reading local Missions…".into(),
            Step::Sending(..) => "Keep this screen open until the host replies.".into(),
            Step::Saved(id) => format!(
                "Kept in place. No copy or restart.\n\n{}\n{id}\n\nUse F8 Kept Mission from a new prompt to send work here.",
                self.title
            ),
            Step::Queued(receipt) => format!(
                "The host accepted the prompt. A new session may wait for capacity.\n\nMission\n{}\n\nRequest ID\n{}",
                receipt.mission, receipt.request_id
            ),
            Step::Blocked(reason) => (*reason).into(),
            _ if !current => "The session or prompt changed. Go back and choose it again.".into(),
            Step::Refused(reason) => {
                if matches!(self.origin, Origin::Draft(_)) {
                    actions.push(("r refresh", Key::Char('r')));
                    show_prompt = true;
                    format!("{reason}\nRefresh the list and choose again.\n\nPrompt")
                } else {
                    format!("{reason}\nGo back and check the session.")
                }
            }
            Step::Review(req) | Step::Unknown(req) => {
                let (button, request_id, description) = match req {
                    Request::Keep(k) => (
                        "Ctrl+S Keep",
                        &k.request_id,
                        format!(
                            "{}\nHost  {}\nSession  {}\n\nKeep the same session, trail and journal. Nothing is copied or restarted.",
                            self.title,
                            self.host,
                            crate::forum_panel::clean(&k.subject.task_id, false)
                        ),
                    ),
                    Request::Prompt(id, p) => {
                        show_prompt = true;
                        let m = &self.options.missions[self.selection];
                        let project = m
                            .project
                            .as_ref()
                            .map(|p| format!("Project  {p}\n"))
                            .unwrap_or_else(|| "No project set\n".to_owned());
                        (
                            "Ctrl+S Send",
                            &p.request_id,
                            format!(
                                "{}\n{project}Host  {}\n{id}\n\nStart a new session in this Mission.\n\nPrompt",
                                m.title, self.host
                            ),
                        )
                    }
                    Request::List { .. } => return,
                };
                if matches!(self.step, Step::Unknown(_)) {
                    actions.insert(0, ("Ctrl+S Retry", Key::Char('s')));
                    format!(
                        "The host may have accepted this request. Retry uses the same ID.\n\nRequest ID\n{request_id}\n\n{description}"
                    )
                } else {
                    actions.insert(0, (button, Key::Char('s')));
                    description
                }
            }
            Step::Choose => return,
        };
        let mut content = Wrapped::new(text.into(), body.width);
        let mut rows = self.rows.borrow_mut();
        if show_prompt {
            if rows.0 != body.width {
                *rows = (
                    body.width,
                    row_starts(self.source.text(), usize::from(body.width)),
                );
            }
            content.indexed(&self.source, &rows.1);
        }
        let end = content.rows.saturating_sub(self.visible.get());
        self.scroll.set(self.scroll.get().min(end));
        content.draw(frame, body, self.scroll.get());
        if end > 0 {
            actions.push(("↑↓ read", Key::Down));
        }
    }
}
