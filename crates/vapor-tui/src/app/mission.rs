// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A manual Mission is a copy of a local prompt. Only an explicit Create can write it.
// The new Mission choice of spec[ref list.create-target].
// spec[impl ui.action.check-before-repeat]

use super::{TuiAction, TuiState};
use crate::{
    document::{Document, row_starts, source_text},
    pointer::WidgetId,
    ui::{color, shortcut_rows_with_targets},
    wrapped::Wrapped,
};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::Style,
    widgets::Paragraph,
};
use std::cell::{Cell, RefCell};
use vapor_proto::{
    ProjectInfo,
    missions::{
        Mission, MissionAction, MissionBrief, MissionCommand, MissionStatus, MissionWake, WorkClass,
    },
    surface,
};

// Match vapor mission create. Saving a brief never starts a pass.
const DAILY: i64 = 120;
const ESTIMATE: i64 = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Step {
    #[default]
    Loading,
    Blocked(&'static str),
    ProjectsUnavailable(&'static str),
    Editing,
    Saving,
    Retrying,
    Unconfirmed,
    Saved,
}

impl Step {
    fn saving(self) -> bool {
        matches!(self, Self::Saving | Self::Retrying)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Review {
    pub(crate) open: bool,
    step: Step,
    request: String,
    host: String,
    projects: Vec<(String, String)>,
    selected: Option<usize>,
    project_changed: bool,
    title: String,
    instructions: String,
    source: Document,
    rows: RefCell<(u16, Vec<usize>)>,
    scroll: Cell<usize>,
    visible: Cell<usize>,
    // The confirmation must have appeared for the current choices.
    confirm: Cell<bool>,
}

impl TuiState {
    /// The caller must check the local person and endpoint again before writing.
    pub fn enable_manual_missions(&mut self) {
        self.manual_missions = true;
    }

    pub(crate) fn reviewing_mission(&self) -> bool {
        self.kept.review.is_some() || self.mission_review.as_ref().is_some_and(|r| r.open)
    }

    pub(super) fn prepare_mission(&mut self) -> Option<TuiAction> {
        if !self.manual_missions
            || self.voice.recording()
            || self.draft.trim().is_empty()
            || self.unresolved_prompt()
        {
            return None;
        }
        if let Some(r) = self.mission_review.as_deref_mut()
            && r.instructions == self.draft
        {
            r.open = true;
            return None;
        }
        let mut r = Review {
            open: true,
            ..Review::default()
        };
        r.step = if self.draft.len() > 65536 {
            Step::Blocked("Use at most 65,536 bytes for a Mission.")
        } else if crate::compose::has_attachments(&self.draft) {
            Step::Blocked("Remove attachments before creating a Mission.")
        } else if crate::voice::parse_command(&self.draft).is_some() {
            Step::Blocked("Enter instructions instead of a voice command.")
        } else {
            r.instructions = self.draft.clone();
            r.source.push(&source_text(&self.draft), Style::default());
            Step::Loading
        };
        let load = r.step == Step::Loading;
        self.mission_review = Some(Box::new(r));
        load.then_some(TuiAction::PrepareMission)
    }

    pub fn mission_projects(&mut self, request: String, host: String, projects: Vec<ProjectInfo>) {
        let Some(r) = self
            .mission_review
            .as_deref_mut()
            .filter(|r| r.step == Step::Loading)
        else {
            return;
        };
        if host.trim().is_empty()
            || (!r.host.is_empty() && r.host != host)
            || request.is_empty()
            || !request.bytes().all(|b| b.is_ascii_digit())
        {
            r.step = Step::Blocked("Check the local host and try again.");
            return;
        }
        let mention = vapor_core::dispatch::extract_at_project(&r.instructions).0;
        let mut names = std::collections::BTreeSet::new();
        for p in projects {
            if p.host_id.as_ref().is_none_or(|h| h.0 != host)
                || !names.insert(p.name.to_lowercase())
            {
                r.step = Step::Blocked("Check the host and its project list, then try again.");
                return;
            }
            if p.name.trim().is_empty()
                || p.name == "*"
                || p.name.len() > 256
                || p.path.len() > 4096
                || !std::path::Path::new(&p.path).is_absolute()
                || p.name.chars().chain(p.path.chars()).any(char::is_control)
                || mention.is_some_and(|name| name != p.name)
            {
                continue;
            }
            r.projects.push((p.name, p.path));
        }
        r.host = host;
        if r.projects.is_empty() {
            r.step = Step::ProjectsUnavailable(if mention.is_some() {
                "The @project is unavailable here. Check the prompt or the local folder."
            } else {
                "No projects here. Open a project on this host and try again."
            });
            return;
        }
        r.request = request;
        r.step = Step::Editing;
    }

    /// The immutable choices reconstruct the same request after a lost acknowledgement.
    pub fn reviewed_mission(&self) -> Option<MissionCommand> {
        let r = self.mission_review.as_deref()?;
        if !self.manual_missions || !r.step.saving() || self.draft != r.instructions {
            return None;
        }
        let (project, cwd) = r.projects.get(r.selected?)?;
        Some(MissionCommand {
            host: r.host.clone(),
            request_id: r.request.clone(),
            mission_id: format!("m-{}", r.request),
            expected_revision: 0,
            action: MissionAction::Create {
                brief: MissionBrief {
                    title: r.title.clone(),
                    instructions: r.instructions.clone(),
                    project: project.clone(),
                    cwd: cwd.clone(),
                    source_task_id: None,
                    spare_capacity: None,
                    work_class: WorkClass::Complex,
                    daily_microfuel: DAILY * 1_000_000,
                    capacity_microfuel: DAILY * 1_000_000,
                    estimate_microfuel: ESTIMATE * 1_000_000,
                    wake: MissionWake::Manual,
                },
            },
        })
    }

    pub fn mission_created(&mut self, saved: &Mission) {
        let confirmed = self.reviewed_mission().is_some_and(|cmd| {
            saved.host == cmd.host
                && saved.id == cmd.mission_id
                && saved.revision == 1
                && saved.status == MissionStatus::Active
                && !saved.pending_wake
                && saved.active_run_id.is_none()
                && matches!(cmd.action, MissionAction::Create { brief } if saved.brief == brief)
        });
        if let Some(r) = self
            .mission_review
            .as_deref_mut()
            .filter(|r| r.step.saving())
        {
            r.step = if confirmed {
                Step::Saved
            } else {
                Step::Unconfirmed
            };
        }
    }

    /// A refused first write can reload the projects. A previous write with a
    /// lost reply may have succeeded, so keep its ID and frozen project.
    pub fn mission_project_changed(&mut self) -> Option<TuiAction> {
        let r = self.mission_review.as_deref_mut()?;
        if !r.step.saving() {
            return None;
        }
        r.confirm.set(false);
        r.scroll.set(0);
        r.project_changed = true;
        if r.step == Step::Retrying {
            r.step = Step::Unconfirmed;
            return None;
        }
        Some(r.load_projects())
    }

    pub fn mission_request_failed(&mut self) {
        if let Some(r) = self.mission_review.as_deref_mut() {
            r.step = match r.step {
                Step::Loading => Step::ProjectsUnavailable(
                    "Could not load projects. Check the local host and try again.",
                ),
                Step::Saving | Step::Retrying => Step::Unconfirmed,
                step => step,
            };
        }
    }

    pub(super) fn mission_review_key(&mut self, key: Key, mods: Mods) -> Option<TuiAction> {
        let r = self.mission_review.as_deref_mut()?;
        if key == Key::Esc && !r.step.saving() {
            self.returning_to_prompt.set(true);
            if matches!(r.step, Step::Saved | Step::Unconfirmed) {
                r.open = false;
                r.confirm.set(false);
            } else {
                self.mission_review = None;
            }
        } else if key == Key::Char('s')
            && mods == Mods::CONTROL
            && matches!(r.step, Step::Editing | Step::Unconfirmed)
            && r.confirm.replace(false)
            && r.instructions == self.draft
        {
            r.project_changed = false;
            r.step = if r.step == Step::Unconfirmed {
                Step::Retrying
            } else {
                Step::Saving
            };
            r.scroll.set(0);
            return Some(TuiAction::CreateMission);
        } else if mods.is_empty() || mods == Mods::SHIFT {
            let offset = r.scroll.get();
            match key {
                Key::Up | Key::Down | Key::Home | Key::End | Key::PageUp | Key::PageDown => {
                    r.scroll.set(crate::scroll::position(
                        key,
                        offset,
                        usize::MAX,
                        r.visible.get(),
                    )?);
                }
                Key::Tab if matches!(r.step, Step::ProjectsUnavailable(_)) => {
                    return Some(r.load_projects());
                }
                _ if r.step == Step::Editing => {
                    match key {
                        Key::Tab => {
                            r.selected = Some(r.selected.map_or(0, |i| (i + 1) % r.projects.len()))
                        }
                        Key::BackTab => {
                            let n = r.projects.len();
                            r.selected = Some((r.selected.unwrap_or(0) + n - 1) % n);
                        }
                        Key::Char(c) if !c.is_control() && r.title.len() < 256 => r.title.push(c),
                        Key::Backspace => {
                            r.title.pop();
                        }
                        _ => return None,
                    }
                    r.confirm.set(false);
                    r.scroll.set(0);
                }
                _ => {}
            }
        }
        None
    }
}

impl Review {
    fn load_projects(&mut self) -> TuiAction {
        self.step = Step::Loading;
        self.projects.clear();
        self.selected = None;
        self.confirm.set(false);
        self.scroll.set(0);
        TuiAction::PrepareMission
    }

    pub(crate) fn draw(&self, frame: &mut Frame, state: &TuiState) {
        self.confirm.set(false);
        let [heading, body, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(frame.area());
        let caption = match self.step {
            Step::Saving | Step::Retrying => "Saving Mission…",
            Step::Saved => "Mission created",
            Step::Unconfirmed => "Creation unconfirmed",
            _ => "New Mission",
        };
        frame.render_widget(
            Paragraph::new(caption).style(Style::new().fg(color(surface::ACCENT))),
            heading,
        );
        let mut actions = Vec::new();
        if self.step == Step::Editing {
            actions.push(("Tab project", Key::Tab));
            if self.selected.is_some()
                && !self.title.trim().is_empty()
                && state.draft == self.instructions
            {
                actions.push(("Ctrl+S Create", Key::Char('s')));
            }
        } else if matches!(self.step, Step::ProjectsUnavailable(_)) {
            actions.push(("Tab load projects", Key::Tab));
        } else if self.step == Step::Unconfirmed {
            actions.push(("Ctrl+S Retry", Key::Char('s')));
        }
        if !self.step.saving() {
            actions.push(("Esc back", Key::Esc));
        }
        if body.is_empty() || keys.is_empty() {
            return;
        }
        let text = match self.step {
            Step::Loading => "Loading local projects…".to_owned(),
            Step::Blocked(message) | Step::ProjectsUnavailable(message) => message.to_owned(),
            _ => {
                let intro = match self.step {
                    Step::Editing if self.project_changed && self.selected.is_none() => {
                        "Project changed. Check the new folder.\n"
                    }
                    Step::Unconfirmed if self.project_changed => {
                        "Project changed. Check Missions for this ID before retrying.\n"
                    }
                    Step::Unconfirmed => {
                        "Retry the same request. Check Missions before starting another.\n"
                    }
                    Step::Saved => "No session started. Open Missions to choose when to run.\n",
                    _ => "",
                };
                let id = if matches!(self.step, Step::Saved | Step::Unconfirmed) {
                    format!("Mission ID  m-{}\n", self.request)
                } else {
                    String::new()
                };
                let title = if self.title.is_empty() {
                    "Type a title".to_owned()
                } else {
                    source_text(&self.title)
                };
                let project = self.selected.map_or_else(
                    || "Choose with Tab".into(),
                    |i| {
                        let (name, path) = &self.projects[i];
                        format!(
                            "{} ({}/{})\n{}",
                            source_text(name),
                            i + 1,
                            self.projects.len(),
                            source_text(path)
                        )
                    },
                );
                format!(
                    "{intro}{id}Title  {title}\nProject  {project}\nHost  {}\nManual start · Complex work\nNo new permissions.\nFuel  {DAILY} per day · {DAILY} cap\nEstimated {ESTIMATE} per pass\n\nInstructions",
                    source_text(&self.host)
                )
            }
        };
        let mut review = Wrapped::new(text.into(), body.width);
        let mut rows = self.rows.borrow_mut();
        if !matches!(
            self.step,
            Step::Loading | Step::Blocked(_) | Step::ProjectsUnavailable(_)
        ) {
            if rows.0 != body.width {
                *rows = (
                    body.width,
                    row_starts(self.source.text(), usize::from(body.width)),
                );
            }
            review.indexed(&self.source, &rows.1);
        }
        let end = review.rows.saturating_sub(usize::from(body.height));
        self.visible.set(usize::from(body.height));
        self.scroll.set(self.scroll.get().min(end));
        review.draw(frame, body, self.scroll.get());
        if end > 0 {
            actions.push(("↑↓ read", Key::Down));
        }
        let labels = actions.iter().map(|a| a.0).collect::<Vec<_>>();
        let controls =
            shortcut_rows_with_targets(keys.width, keys.height, &labels, |i, mut rect| {
                rect.y += keys.y;
                let key = actions[i].1;
                if key == Key::Char('s') {
                    self.confirm.set(true);
                }
                state.record(rect, WidgetId::MissionKey(key));
            });
        frame.render_widget(Paragraph::new(controls), keys);
    }
}
