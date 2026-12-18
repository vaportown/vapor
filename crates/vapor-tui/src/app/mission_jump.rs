// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep the Mission, its newest pass and the discussion about it distinct.
//! Rebuild each target from current host records before acting on a frame.

use super::{SessionSource, TuiAction, TuiState, unique_session};
use crate::{forum_panel::clean, pointer::WidgetId, scroll::Pane, ui::color};
use crossterm::event::KeyCode as Key;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::{
    TaskRecord,
    missions::{Mission, MissionStatus},
    surface,
};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Jump {
    host: String,
    mission: String,
    revision: Option<u64>,
    destination: Destination,
}

#[derive(Clone, PartialEq, Eq)]
enum Destination {
    Session(SessionSource),
    Parent(SessionSource),
    Retry(String),
}

impl std::fmt::Debug for Jump {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mission jump").finish_non_exhaustive()
    }
}

impl Jump {
    pub(super) fn shortcut(&self) -> (Key, &'static str) {
        match self.destination {
            Destination::Session(_) => (Key::Char('s'), "s latest session"),
            Destination::Parent(_) if self.revision.is_some() => {
                (Key::Char('b'), "b return to Mission")
            }
            Destination::Parent(_) => (Key::Char('b'), "b reload Missions"),
            Destination::Retry(_) => (Key::Char('r'), "r retry session"),
        }
    }
}

// The dispatcher uses the pass ID for both the record and its Mission facet.
// A shared project, title or launch time cannot establish this relationship.
fn parent(task: &TaskRecord) -> Option<&str> {
    let facet = task.facets.get("vapor.mission")?;
    let id = facet["mission_id"].as_str()?;
    (!id.is_empty() && facet["run_id"].as_str()? == task.id).then_some(id)
}

impl TuiState {
    pub(super) fn unique_mission(&self, host: &str, id: &str) -> Option<(usize, &Mission)> {
        let mut matches = self
            .missions
            .iter()
            .enumerate()
            .filter(|(_, m)| m.host == host && m.id == id);
        let found = matches.next()?;
        matches.next().is_none().then_some(found)
    }

    fn latest_child(&self) -> Option<(Jump, String)> {
        let m = self.missions.get(self.mission_selection)?;
        let run = self.mission_history.latest_run(m)?;
        let child = unique_session(&self.tasks, &m.host, run).filter(|task| {
            parent(task) == Some(m.id.as_str())
                && self.unique_mission(&m.host, &m.id).is_some()
                && (m.status != MissionStatus::Active
                    || m.active_run_id
                        .as_deref()
                        .is_none_or(|active| active == run))
        });
        let (destination, label) = match child {
            Some(task) => (
                Destination::Session(SessionSource::capture(task)),
                format!("s Latest session  {}", clean(&task.title, false)),
            ),
            None => (
                Destination::Retry(run.into()),
                "Session unavailable · r Retry".to_owned(),
            ),
        };
        Some((
            Jump {
                host: m.host.clone(),
                mission: m.id.clone(),
                revision: Some(m.revision),
                destination,
            },
            label,
        ))
    }

    fn parent_mission(&self) -> Option<(Jump, String)> {
        let task = self.selected_task()?;
        let host = &task.host_id.as_ref()?.0;
        let mission = if task.facets.contains_key("vapor.mission") {
            parent(task)?
        } else {
            self.discussion_mission(task)?
        };
        let source = SessionSource::capture(task);
        if !source.matches(unique_session(&self.tasks, host, &task.id)?) {
            return None;
        }
        let current = self.unique_mission(host, mission).map(|(_, m)| m);
        let label = current.map_or_else(
            || "b Missions · reload".into(),
            |m| format!("b Mission  {}", clean(&m.brief.title, false)),
        );
        Some((
            Jump {
                host: host.clone(),
                mission: mission.into(),
                revision: current.map(|m| m.revision),
                destination: Destination::Parent(source),
            },
            label,
        ))
    }

    fn mission_jump(&self) -> Option<(Jump, String)> {
        if self.editor != InputMode::Normal
            || self.replying()
            || self.panel_focused()
            || self.original.is_some()
            || self.chapters.is_some()
            || self.apps.is_some()
            || self.workflows.is_some()
        {
            return None;
        }
        match self.workspace {
            WorkspaceTab::Missions if self.mission_detail => self.latest_child(),
            // Even folded, a temporary reader owns b until Back restores the panel.
            WorkspaceTab::Sessions if !self.temporary_reader() => self.parent_mission(),
            _ => None,
        }
    }

    // Save a true end-of-page position across a resize while reading the
    // session. Otherwise keep the ordinary Mission reader's current offset.
    pub(super) fn leave_mission(&mut self) {
        if self
            .viewport(Pane::Page)
            .is_some_and(|page| page.first > 0 && page.first == page.last)
        {
            self.page_scroll.set(usize::MAX);
        }
        self.workspace = WorkspaceTab::Sessions;
        self.frame.borrow_mut().clear();
    }

    pub(super) fn open_linked_session(&mut self, source: &SessionSource) -> bool {
        let Some(task) = source
            .host
            .as_ref()
            .and_then(|host| unique_session(&self.tasks, &host.0, &source.task_id))
            .filter(|task| source.matches(task))
        else {
            return false;
        };
        let previous = self.browser.clone();
        self.browser.set_query("");
        self.browser.select_record(task);
        let previous_work = self.work.clone();
        self.focus_session();
        self.present();
        if !self
            .selected_task()
            .is_some_and(|task| source.matches(task))
        {
            self.browser = previous;
            self.work = previous_work;
            self.present();
            return false;
        }
        self.leave_mission();
        self.open_session_detail();
        true
    }

    pub(super) fn mission_jump_key(&mut self, key: Key) -> Option<TuiAction> {
        let shown = self
            .frame
            .borrow()
            .mission_jump()
            .filter(|jump| jump.shortcut().0 == key)?
            .clone();
        self.follow_mission_jump(&shown)
    }

    // A stale pointer event must not become a keypress in a different pane.
    // spec[impl mission.reader.target] spec[impl mission.reference.host-qualified+2]
    pub(crate) fn follow_mission_jump(&mut self, shown: &Jump) -> Option<TuiAction> {
        let (jump, _) = self.mission_jump()?;
        if &jump != shown {
            return None;
        }
        match jump.destination {
            Destination::Session(source) => {
                self.open_linked_session(&source);
                None
            }
            Destination::Retry(_) => {
                self.mission_history.clear();
                self.frame.borrow_mut().clear();
                Some(TuiAction::LoadMissions)
            }
            Destination::Parent(_) => {
                let selected = self
                    .unique_mission(&jump.host, &jump.mission)
                    .map(|(i, _)| i);
                if !self.mission_detail || selected != Some(self.mission_selection) {
                    self.mission_reading.clear();
                    self.mission_history.clear();
                    self.page_scroll.set(0);
                }
                self.mission_detail = selected.is_some();
                self.mission_selection = selected.unwrap_or(0);
                self.workspace = WorkspaceTab::Missions;
                self.detail_reader.clear();
                self.frame.borrow_mut().clear();
                self.status_message = None;
                Some(TuiAction::LoadMissions)
            }
        }
    }

    pub(crate) fn mission_jump_area(&self, frame: &mut Frame, area: Rect) -> Rect {
        if area.height < 6 || area.width < 18 {
            return area;
        }
        let Some((jump, mut label)) = self.mission_jump() else {
            return area;
        };
        if matches!(jump.destination, Destination::Retry(_)) && area.width < 29 {
            label = "r Retry session".into();
        }
        let target = WidgetId::MissionJump(Box::new(jump));
        let mut style = Style::new().fg(color(surface::ACCENT));
        if self.hovered(&target) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        let line = Line::styled(label, style);
        let rect = Rect::new(
            area.x,
            area.bottom() - 1,
            line.width().min(usize::from(area.width)) as u16,
            1,
        );
        frame.render_widget(line, rect);
        self.record(rect, target);
        Rect {
            height: area.height - 1,
            ..area
        }
    }
}
