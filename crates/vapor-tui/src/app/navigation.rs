// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Use the painted page for navigation. Crossing a remote page boundary
//! requires a further scroll at its edge, so the last rows are always readable.
use super::{ActivePane, TuiAction, TuiState};
use crate::scroll::{Pane, position};
use crossterm::event::KeyCode as Key;
use vapor_app_core::WorkspaceTab as Tab;
use vapor_proto::ViewNode;

impl TuiState {
    pub(super) fn session_at(&mut self, index: usize) {
        let missions = self.work_rows().count();
        if index < missions {
            let target = self.work_rows().nth(index).map(|row| row.target());
            if let Some(target) = target {
                self.select_work_mission(&target);
            }
            return;
        }
        let Some(row) = self
            .sessions
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .nth(index - missions)
        else {
            return;
        };
        if self.mission_focused() || !row.selected {
            self.status_message = None;
            self.browser.select_record(&row.task);
            self.focus_session();
            if self.sessions.viewport == vapor_proto::ViewportClass::Regular {
                self.detail_open = false;
            }
            self.present();
        }
    }

    pub(crate) fn session_page(&mut self, key: Key) {
        if self.move_grid(key) {
            // A section can end with fewer cards than the grid has columns.
            // Follow its actual bands, including on a burst before repaint.
            let columns = self.frame.borrow().grid_columns;
            let offset = &self.lists.sessions;
            let mut first = self.work_rows().count();
            if offset.get() < first {
                self.step_list(Pane::Sessions, key);
                return;
            }
            let mut previous = first.saturating_sub(1);
            for band in self
                .sessions
                .sections
                .iter()
                .flat_map(|s| s.rows.chunks(columns))
            {
                let end = first + band.len();
                if offset.get() < end {
                    let last = self.viewport(Pane::Sessions).map_or(0, |v| v.last);
                    offset.set(if key == Key::Down {
                        end.min(last)
                    } else {
                        previous
                    });
                    break;
                }
                previous = first;
                first = end;
            }
            return;
        }
        self.step_list(Pane::Sessions, key);
        self.session_key(key);
    }

    fn session_key(&mut self, key: Key) {
        let missions = self.work_rows().count();
        let selected = if self.mission_focused() {
            let Some(index) = self.work_rows().position(|row| row.selected(self)) else {
                self.session_at(if key == Key::End {
                    self.work_count().saturating_sub(1)
                } else {
                    0
                });
                return;
            };
            index
        } else {
            missions
                + self
                    .sessions
                    .sections
                    .iter()
                    .flat_map(|s| &s.rows)
                    .position(|row| row.selected)
                    .unwrap_or(0)
        };
        let count = self.work_count();
        if let Some(next) = position(
            key,
            selected,
            count.saturating_sub(1),
            self.visible(Pane::Sessions),
        ) {
            self.session_at(next);
        }
    }

    pub(crate) fn scroll_workspace(&mut self, key: Key) -> Option<TuiAction> {
        self.navigate_workspace(key, true)
    }

    // spec[impl ui.focus.navigation]
    pub(crate) fn lifecycle_active(&self) -> bool {
        !self.plugins.is_empty() && (self.lifecycle_focused || self.workspace_pages.is_empty())
    }

    pub(super) fn navigate_workspace(&mut self, key: Key, scroll_list: bool) -> Option<TuiAction> {
        let select = |pane, value, count: usize| {
            if scroll_list {
                self.step_list(pane, key);
            }
            position(key, value, count.saturating_sub(1), self.visible(pane))
        };
        match self.workspace {
            Tab::Sessions if scroll_list => self.session_page(key),
            Tab::Sessions => self.session_key(key),
            Tab::Pool => {
                let pane = Pane::Pool(self.active_pane);
                match self.active_pane {
                    ActivePane::Pool => {
                        self.selected_account =
                            select(pane, self.selected_account, self.snapshot.accounts.len())?
                    }
                    ActivePane::Sessions => {
                        self.selected_session =
                            select(pane, self.selected_session, self.snapshot.leases.len())?
                    }
                }
                self.status_message = None;
            }
            Tab::Forum => {
                if let Some(view) = &self.forum_view {
                    let bounds = self.viewport(Pane::Thread);
                    let last = bounds.map_or(usize::MAX, |v| v.last);
                    let current = view.offset.get();
                    let next = position(key, current, last, self.visible(Pane::Thread))?;
                    // Ignore input for an outgoing page while its successor loads.
                    let Some(ViewNode::ThreadView { start, .. }) = self.forum_page() else {
                        return None;
                    };
                    if start.as_ref() != self.forum_cursor() {
                        return None;
                    }
                    if bounds.is_some_and(|v| v.first == current) && next == current {
                        match key {
                            Key::Down | Key::PageDown => return self.forum_forward(),
                            Key::Up | Key::PageUp => {
                                self.forum_cursors.pop()?;
                                self.forum_return_end = true;
                                return Some(TuiAction::LoadForum);
                            }
                            _ => {}
                        }
                    }
                    view.offset.set(next);
                } else if !self.forum_index.reading.get() && !crate::scroll::page_key(key) {
                    self.forum_selection = select(
                        Pane::Threads,
                        self.forum_selection,
                        self.forum_threads().len(),
                    )?;
                }
            }
            Tab::Missions if self.mission_detail => {
                self.mission_history.reverse(key);
                if let Some(view) = self.viewport(Pane::Page)
                    && self.page_scroll.get() == view.first
                {
                    let start = self.mission_history.top.get().min(view.last);
                    match key {
                        Key::Down | Key::PageDown if view.first == view.last => {
                            return self.pass_key(key);
                        }
                        Key::Up | Key::PageUp if self.mission_history.newer() => {
                            if view.first == start {
                                return self.pass_key(key);
                            }
                            if view.first > start {
                                self.scroll_page(key);
                                self.page_scroll.set(self.page_scroll.get().max(start));
                                return None;
                            }
                        }
                        _ => {}
                    }
                }
                self.scroll_page(key);
            }
            Tab::Missions => {
                let next = select(Pane::Missions, self.mission_selection, self.missions.len())?;
                if next == self.mission_selection
                    && let Some(view) = self.viewport(Pane::Missions)
                {
                    match key {
                        Key::Down | Key::PageDown
                            if self.mission_has_next && view.first == view.last =>
                        {
                            return Some(TuiAction::NextMissions);
                        }
                        Key::Up | Key::PageUp
                            if view.first == 0 && !self.mission_cursors.is_empty() =>
                        {
                            return Some(TuiAction::PreviousMissions);
                        }
                        _ => {}
                    }
                }
                self.mission_selection = next;
            }
            Tab::Plugins if self.workspace_page.is_some() => self.scroll_page(key),
            Tab::Plugins => {
                let (pane, row, count) = if self.lifecycle_active() {
                    (
                        Pane::Lifecycle,
                        self.lifecycle_selection,
                        self.plugins.len(),
                    )
                } else {
                    (
                        Pane::Catalog,
                        self.page_selection,
                        self.workspace_pages.len(),
                    )
                };
                // A refresh can shrink either list. Start from the painted row.
                let current = row.min(count.checked_sub(1)?);
                self.seek(pane, select(pane, current, count)?);
            }
        }
        None
    }

    pub(super) fn forum_forward(&mut self) -> Option<TuiAction> {
        let next = self.next_forum_cursor()?.clone();
        if self.forum_cursors.contains(&next) {
            return None;
        }
        self.forum_cursors.push(next);
        Some(TuiAction::LoadForum)
    }

    fn scroll_page(&self, key: Key) {
        let last = self.viewport(Pane::Page).map_or(usize::MAX, |v| v.last);
        if key == Key::End {
            // The next frame may wrap at a different width.
            self.page_scroll.set(usize::MAX);
            return;
        }
        if let Some(next) = position(key, self.page_scroll.get(), last, self.visible(Pane::Page)) {
            self.page_scroll.set(next);
        }
    }

    /// Reconcile a host page without replacing an opened Mission when an
    /// earlier scroll request arrives late. Restore the bottom on page-up.
    // spec[impl mission.reference.host-qualified+2]
    pub fn replace_mission_page(
        &mut self,
        missions: Vec<vapor_proto::missions::Mission>,
        cursors: Vec<String>,
        has_next: bool,
    ) {
        let same = cursors == self.mission_cursors;
        if !same && self.mission_detail {
            return;
        }
        let old = self.missions.get(self.mission_selection);
        let position = old.and_then(|old| {
            missions
                .iter()
                .position(|m| m.host == old.host && m.id == old.id)
        });
        self.mission_selection = if same {
            position.unwrap_or(0)
        } else if cursors.len() < self.mission_cursors.len() {
            missions.len().saturating_sub(1)
        } else {
            0
        };
        let revised = old
            .zip(position)
            .is_some_and(|(old, pos)| old.revision != missions[pos].revision);
        self.mission_detail &= same && position.is_some();
        if !self.mission_detail || revised {
            self.mission_history.clear();
        }
        let changed = self.missions != missions || self.mission_has_next != has_next;
        self.missions = missions;
        self.mission_has_next = has_next;
        self.mission_cursors = cursors;
        self.mission_notice = None;
        if changed {
            self.recheck_work();
            if self.work.returning && !self.mission_detail {
                self.work.returning = false;
                self.workspace = Tab::Sessions;
                self.frame.borrow_mut().clear();
            }
        }
        self.recheck_mission_workflows();
        if self.workspace == Tab::Missions && (!same || revised || position.is_none()) {
            self.frame.borrow_mut().clear();
        }
    }

    /// Only reposition a reader or cursor. A drag never activates an item.
    pub(crate) fn seek(&mut self, pane: Pane, offset: usize) {
        match (self.workspace, pane) {
            (_, Pane::Guide) => {
                if let Some(guide) = &self.guide {
                    guide.reading.borrow_mut().seek(offset);
                }
            }
            (_, Pane::Menu) => self.menu_selection = offset,
            (Tab::Sessions, Pane::Sessions) => self.session_at(offset),
            (Tab::Sessions, Pane::Detail) => self.detail_reader.seek(offset),
            (Tab::Sessions, Pane::Original) => self.seek_original(offset),
            (Tab::Pool, Pane::Pool(pane)) => {
                self.active_pane = pane;
                match pane {
                    ActivePane::Pool => {
                        self.selected_account =
                            offset.min(self.snapshot.accounts.len().saturating_sub(1))
                    }
                    ActivePane::Sessions => {
                        self.selected_session =
                            offset.min(self.snapshot.leases.len().saturating_sub(1))
                    }
                }
            }
            (Tab::Missions, Pane::Missions) if !self.mission_detail => {
                self.mission_selection = offset.min(self.missions.len().saturating_sub(1))
            }
            (Tab::Plugins, Pane::Catalog) => {
                self.lifecycle_focused = false;
                self.page_selection = offset.min(self.workspace_pages.len().saturating_sub(1));
            }
            (Tab::Plugins, Pane::Lifecycle) => {
                self.lifecycle_focused = true;
                self.lifecycle_selection = offset.min(self.plugins.len().saturating_sub(1));
            }
            (Tab::Forum, Pane::Threads) => self.forum_index.seek(offset),
            (Tab::Forum, Pane::Thread) => {
                if let Some(view) = &self.forum_view {
                    view.offset.set(offset);
                }
            }
            (Tab::Missions | Tab::Plugins, Pane::Page) => self.page_scroll.set(offset),
            _ => {}
        }
    }
}
