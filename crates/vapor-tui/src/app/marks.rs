// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Personal session marks. The host alone can attest that the selected pane
//! has closed. A Stop receipt is never an Archive receipt.

use super::{InputMode, TaskRecord, TuiAction, TuiState, same_menu_target};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use vapor_app_core::{PresentedSessionSection, SessionPresentation};
use vapor_proto::TaskState;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    pinned: bool,
    archived: bool,
}

/// Store neither the task name nor what the person was working on.
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Marks(BTreeMap<String, Mark>);

fn key(task: &TaskRecord) -> String {
    let id = (
        &task.host_id,
        &task.id,
        task.created_at_secs,
        &task.session_id,
    );
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&id).expect("session identifiers"))
    )
}

fn working(task: &TaskRecord) -> bool {
    matches!(task.state, TaskState::Working | TaskState::Launching)
}

fn can_hide(task: &TaskRecord) -> bool {
    !working(task) && task.attention.is_none()
}

impl Marks {
    fn get(&self, task: &TaskRecord) -> Mark {
        if self.0.is_empty() {
            return Mark::default();
        }
        self.0.get(&key(task)).copied().unwrap_or_default()
    }

    pub fn valid(&self) -> bool {
        self.0.len() <= 8192
            && self.0.iter().all(|(k, mark)| {
                k.len() == 64
                    && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    && *mark != Mark::default()
            })
    }

    // A concurrent terminal can edit a different session. Never silently
    // overwrite a newer decision about this one.
    pub fn apply(&mut self, request: &Request) -> bool {
        if self.get(&request.task) != request.previous {
            return false;
        }
        let mut mark = request.previous;
        match request.change {
            Change::Stop => return false,
            Change::Pin => mark.pinned = !mark.pinned,
            Change::Archive => mark.archived = true,
            Change::Restore => mark.archived = false,
        }
        let id = key(&request.task);
        if mark == Mark::default() {
            self.0.remove(&id);
        } else {
            self.0.insert(id, mark);
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Pin,
    Archive,
    Stop,
    Restore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub task: TaskRecord,
    pub change: Change,
    previous: Mark,
}

impl Request {
    fn same_pane(&self, task: &TaskRecord) -> bool {
        same_menu_target(&self.task, task) && self.task.pid == task.pid
    }

    fn matches(&self, task: &TaskRecord) -> bool {
        self.same_pane(task)
            && self.task.updated_at_secs == task.updated_at_secs
            && self.task.state == task.state
            && self.task.attention == task.attention
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Grid {
    marks: Option<Marks>,
    archive: bool,
    hidden: usize,
    confirm: Option<Arc<Request>>,
    pending: Option<Arc<Request>>,
}

// spec[impl session.grid.pin] spec[impl session.archive.reversible+2]
impl TuiState {
    pub fn set_session_marks(&mut self, marks: Option<Marks>) {
        if marks == self.grid.marks {
            return;
        }
        let menu = self.current_menu();
        self.frame.borrow_mut().clear();
        if marks.is_none() {
            self.grid = Grid::default();
        }
        self.grid.marks = marks;
        self.present();
        self.close_replaced_menu(menu);
        self.expire_mark_menu();
    }

    pub(crate) fn can_manage_sessions(&self) -> bool {
        self.grid.marks.is_some()
    }

    pub fn showing_archive(&self) -> bool {
        self.grid.archive
    }

    pub(crate) fn session_count(&self) -> usize {
        self.tasks.len().saturating_sub(self.grid.hidden)
    }

    pub(crate) fn archive_shortcut(&self) -> &'static str {
        if self.showing_archive() {
            "a Sessions"
        } else {
            "a Archive"
        }
    }

    pub(super) fn toggle_archive(&mut self) {
        if !self.can_manage_sessions() {
            return;
        }
        self.grid.archive = !self.grid.archive;
        self.detail_open = false;
        self.focus_session();
        self.close_original();
        self.detail_reader.clear();
        self.frame.borrow_mut().clear();
        self.browser.set_query("");
        self.browser.select_task_id(None);
        self.status_message = None;
        self.present();
    }

    pub(super) fn apply_marks(
        grid: &mut Grid,
        tasks: &[TaskRecord],
        view: &mut SessionPresentation,
    ) {
        let Some(marks) = &grid.marks else { return };
        if !grid.archive && marks.0.is_empty() {
            grid.hidden = 0;
            return;
        }
        let hidden =
            |task: &TaskRecord, mark: Mark| (mark.archived && can_hide(task)) != grid.archive;
        let mut pinned = Vec::new();
        let mut invisible = 0;
        for section in &mut view.sections {
            let mut base = Vec::with_capacity(section.rows.len());
            for row in section.rows.drain(..) {
                let mark = marks.get(&row.task);
                if hidden(&row.task, mark) {
                    invisible += 1;
                } else if mark.pinned {
                    pinned.push(row);
                } else {
                    base.push(row);
                }
            }
            section.rows = base;
        }
        view.sections.retain(|s| !s.rows.is_empty());
        view.total_matching -= invisible;
        grid.hidden = if view.query.is_empty() {
            invisible
        } else {
            tasks.iter().filter(|t| hidden(t, marks.get(t))).count()
        };
        if let Some(first) = pinned.first() {
            view.sections.insert(
                0,
                PresentedSessionSection {
                    title: "Pinned".into(),
                    bucket: first.bucket,
                    rows: pinned,
                },
            );
        }
    }

    fn dismiss_mark_menu(&mut self) {
        self.grid.confirm = None;
        if self.editor == InputMode::ContextMenu {
            self.frame.borrow_mut().clear();
            self.editor = InputMode::Normal;
            self.menu_selection = 0;
        }
    }

    pub(super) fn expire_mark_menu(&mut self) {
        let Some(confirm) = self.grid.confirm.as_ref() else {
            return;
        };
        if self.editor != InputMode::ContextMenu
            || !self
                .selected_task()
                .is_some_and(|task| confirm.matches(task))
            || !self
                .grid
                .marks
                .as_ref()
                .is_some_and(|m| m.get(&confirm.task) == confirm.previous)
            || !self
                .unique_target(&confirm.task)
                .is_some_and(|t| confirm.matches(t))
        {
            self.dismiss_mark_menu();
        }
    }

    // An archive request is addressed by task ID. A second matching row,
    // even on another host, makes that address ambiguous.
    fn unique_target(&self, task: &TaskRecord) -> Option<&TaskRecord> {
        let mut targets = self.tasks.iter().filter(|t| t.id == task.id);
        let current = targets.next()?;
        targets.next().is_none().then_some(current)
    }

    pub(crate) fn mark_menu_title(&self) -> &'static str {
        match self.grid.confirm.as_ref().map(|r| r.change) {
            Some(Change::Stop) => "Stop before archiving?",
            Some(Change::Archive) => "Archive session?",
            _ => "Session actions",
        }
    }

    pub(crate) fn add_mark_actions(&self, items: &mut Vec<(String, String)>) {
        let Some(marks) = self.grid.marks.as_ref() else {
            return;
        };
        let Some(task) = self.selected_task() else {
            return;
        };
        if self.grid.pending.is_some()
            || task.id.starts_with("mission-")
            || self.unique_target(task).is_none()
        {
            return;
        }
        if let Some(request) = &self.grid.confirm {
            items.clear();
            items.push(("mark.cancel".into(), "Cancel".into()));
            let title = if request.change == Change::Stop {
                "Stop · keep visible"
            } else if matches!(request.task.state, TaskState::Failed | TaskState::Exited) {
                "Archive session"
            } else {
                "Close & archive"
            };
            items.push(("mark.confirm".into(), title.into()));
        } else if self.showing_archive() {
            items.push(("mark.restore".into(), "Unarchive".into()));
        } else {
            let pin = if marks.get(task).pinned {
                "Unpin"
            } else {
                "Pin"
            };
            items.push(("mark.pin".into(), pin.into()));
            items.push(("mark.archive".into(), "Archive…".into()));
        }
    }

    // spec[impl session.archive.stop-before-close] spec[impl session.archive.close-owned-pane]
    pub(super) fn select_mark(&mut self, id: &str) -> Option<TuiAction> {
        let confirmation = self.grid.confirm.take();
        self.dismiss_mark_menu();
        let marks = self.grid.marks.as_ref()?;
        let task = self.selected_task()?;
        if self.grid.pending.is_some()
            || task.id.starts_with("mission-")
            || self.unique_target(task).is_none()
        {
            return None;
        }
        let change = match id {
            "mark.confirm" if confirmation.as_ref().is_some_and(|r| r.matches(task)) => {
                confirmation?.change
            }
            "mark.restore" if self.showing_archive() => Change::Restore,
            "mark.pin" if !self.showing_archive() => Change::Pin,
            "mark.archive" if !self.showing_archive() => {
                if working(task) {
                    Change::Stop
                } else if can_hide(task) {
                    Change::Archive
                } else {
                    self.status_message = Some("Resolve the request before archiving.".into());
                    return None;
                }
            }
            _ => return None,
        };
        let request = Arc::new(Request {
            previous: marks.get(task),
            task: task.clone(),
            change,
        });
        if id == "mark.archive" {
            self.grid.confirm = Some(request);
            self.editor = InputMode::ContextMenu;
            return None;
        }
        self.grid.pending = Some(request.clone());
        self.status_message = Some("Checking session…".into());
        Some(TuiAction::SessionMark(request))
    }

    fn pending_target(&self, request: &Arc<Request>) -> Option<&TaskRecord> {
        self.grid
            .pending
            .as_ref()
            .filter(|r| Arc::ptr_eq(r, request))?;
        self.unique_target(&request.task)
    }

    pub fn session_mark_current(&self, request: &Arc<Request>) -> bool {
        self.pending_target(request)
            .is_some_and(|task| request.matches(task))
    }

    /// Only after a Closed receipt. The task feed may publish the result of
    /// that close before the corresponding HTTP response reaches this client.
    pub fn session_mark_after_close(&self, request: &Arc<Request>) -> bool {
        request.change == Change::Archive
            && self.pending_target(request).is_some_and(|task| {
                request.matches(task)
                    || (matches!(request.task.state, TaskState::Idle | TaskState::Waiting)
                        && task.state == TaskState::Exited
                        && task.updated_at_secs >= request.task.updated_at_secs
                        && task.attention.is_none()
                        && request.same_pane(task))
            })
    }

    pub fn finish_session_mark(
        &mut self,
        request: &Arc<Request>,
        saved: Option<Marks>,
        message: &str,
    ) {
        if self
            .grid
            .pending
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(r, request))
        {
            self.grid.pending = None;
            if let Some(marks) = saved {
                self.set_session_marks(Some(marks));
            }
            self.status_message = Some(message.into());
        }
    }
}
