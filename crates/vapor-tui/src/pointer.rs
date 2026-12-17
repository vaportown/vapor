// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Mouse targets are registered by the widgets that actually drew the current frame.
use crate::{TuiAction, TuiState};
use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use vapor_app_core::InputMode;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WidgetId {
    Overlay,
    Sessions,
    MenuItem(usize),
    PoolRow(crate::ActivePane, usize),
    Tab(char),
    AppKey(KeyCode),
    MissionKey(KeyCode),
    AppRow(usize),
    Pages,
    Session(Option<vapor_proto::HostId>, String),
    DetailBody,
    Chapter,
    Reply,
    Chat,
    Original,
    Panel(crate::app::panel::Control),
    DetailPage(KeyCode),
    Page(String, String),
    NewPrompt,
    Search,
    RexPane,
    Back,
    KeepAwake,
    PageBody,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FrameCtx {
    pub grid_columns: usize,
    pub side_by_side: bool,
    pub app_choice: Option<usize>,
    pub attachment: Option<Rect>,
    pub file: Option<Rect>,
    pub reader_confirmation: std::sync::Weak<()>,
    regions: Vec<(Rect, WidgetId)>,
    pub provider_marks: Vec<crate::provider_marks::Mark>,
}

impl FrameCtx {
    pub fn clear(&mut self) {
        self.grid_columns = 0;
        self.side_by_side = false;
        self.app_choice = None;
        self.attachment = None;
        self.file = None;
        self.reader_confirmation = std::sync::Weak::new();
        self.regions.clear();
        self.provider_marks.clear();
    }

    pub fn record(&mut self, area: Rect, id: WidgetId) {
        if !area.is_empty() {
            self.regions.push((area, id));
        }
    }

    // A pane or selection change can arrive after painting and before a click.
    pub fn invalidate_rex(&mut self) {
        self.regions
            .retain(|(_, target)| !matches!(target, WidgetId::RexPane));
    }

    fn target(&self, col: u16, row: u16) -> Option<&WidgetId> {
        self.regions
            .iter()
            .rev()
            .find(|(area, _)| area.contains(Position::new(col, row)))
            .map(|(_, id)| id)
    }
}

impl TuiState {
    pub(crate) fn record(&self, area: Rect, id: WidgetId) {
        self.frame.borrow_mut().record(area, id);
    }

    pub(crate) fn hovered(&self, target: &WidgetId) -> bool {
        self.hover.as_ref() == Some(target)
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> Option<TuiAction> {
        if self.workflows.is_some() {
            return None;
        }
        let target = self.frame.borrow().target(event.column, event.row).cloned();
        if matches!(event.kind, MouseEventKind::Moved) {
            self.hover = target;
            return None;
        }
        // Modified clicks are reserved for terminal selection and native hyperlinks.
        if !event.modifiers.is_empty() {
            return None;
        }
        let left = event.kind == MouseEventKind::Down(MouseButton::Left);
        if left
            && self.editor == InputMode::Composer
            && !self.reviewing_mission()
            && matches!(target, Some(WidgetId::MissionKey(KeyCode::Char('n'))))
        {
            return self
                .handle_modified_key(KeyCode::Char('n'), crossterm::event::KeyModifiers::CONTROL);
        }
        if self.replying() && left && !matches!(target, Some(WidgetId::Reply | WidgetId::Chat)) {
            return self.handle_key(KeyCode::Esc);
        }
        if self.reviewing_mission() {
            return match (target, event.kind) {
                (Some(WidgetId::MissionKey(KeyCode::Char('s'))), _) if left => self
                    .handle_modified_key(
                        KeyCode::Char('s'),
                        crossterm::event::KeyModifiers::CONTROL,
                    ),
                (Some(WidgetId::MissionKey(key)), _) if left => self.handle_key(key),
                (_, MouseEventKind::ScrollUp) => self.handle_key(KeyCode::Up),
                (_, MouseEventKind::ScrollDown) => self.handle_key(KeyCode::Down),
                _ => None,
            };
        }
        if let Some(page) = &mut self.apps {
            let key = match (target, event.kind) {
                (Some(WidgetId::AppKey(key)), _) if left => key,
                (Some(WidgetId::AppRow(index)), _) if left => page.select(index)?,
                (_, MouseEventKind::ScrollUp) => KeyCode::Up,
                (_, MouseEventKind::ScrollDown) => KeyCode::Down,
                _ => return None,
            };
            return self.handle_key(key);
        }
        if self.editor != InputMode::Normal {
            if self.editor == InputMode::ContextMenu {
                match (target, event.kind) {
                    (Some(WidgetId::MenuItem(i)), MouseEventKind::Down(MouseButton::Left)) => {
                        self.menu_selection = i;
                        return self.handle_key(KeyCode::Enter);
                    }
                    (
                        Some(WidgetId::MenuItem(_) | WidgetId::Overlay),
                        MouseEventKind::ScrollDown,
                    ) => return self.handle_key(KeyCode::Down),
                    (Some(WidgetId::MenuItem(_) | WidgetId::Overlay), MouseEventKind::ScrollUp) => {
                        return self.handle_key(KeyCode::Up);
                    }
                    (Some(WidgetId::Overlay), _) => {}
                    (_, MouseEventKind::Down(MouseButton::Left)) => {
                        return self.handle_key(KeyCode::Esc);
                    }
                    _ => {}
                }
            }
            return None;
        }
        use crate::app::panel::Control as PanelControl;
        let target = target?;
        if self.editing_reader()
            && !matches!(&target, WidgetId::Panel(control) if self.reader_control_allowed(control))
        {
            return None;
        }
        if left && !matches!(target, WidgetId::Panel(_)) && self.panel_focused() {
            self.panel_key(KeyCode::Char('v'));
        }
        match (&target, event.kind) {
            (WidgetId::Panel(control), _) if left => self.panel_control(control.clone()),
            (
                WidgetId::Panel(
                    PanelControl::ForumBody | PanelControl::Thread(_) | PanelControl::Result(_),
                ),
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown,
            ) => self.panel_control(PanelControl::FindKey(
                if event.kind == MouseEventKind::ScrollUp {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                },
            )),
            (WidgetId::PoolRow(pane, index), kind)
                if self.workspace == vapor_app_core::WorkspaceTab::Pool =>
            {
                let key = match kind {
                    MouseEventKind::ScrollDown => KeyCode::Down,
                    MouseEventKind::ScrollUp => KeyCode::Up,
                    _ if left => {
                        self.active_pane = *pane;
                        self.status_message = None;
                        match pane {
                            crate::ActivePane::Pool => self.selected_account = *index,
                            crate::ActivePane::Sessions => self.selected_session = *index,
                        }
                        return None;
                    }
                    _ => return None,
                };
                self.active_pane = *pane;
                self.handle_key(key)
            }
            (WidgetId::MissionKey(KeyCode::Char('x')), _)
                if left
                    && self.workspace == vapor_app_core::WorkspaceTab::Missions
                    && self.mission_detail =>
            {
                self.handle_key(KeyCode::Char('x'))
            }
            (WidgetId::Original, MouseEventKind::ScrollUp) => self.original_key(KeyCode::Up),
            (WidgetId::Original, MouseEventKind::ScrollDown) => self.original_key(KeyCode::Down),
            (WidgetId::Chat, _) if left => {
                self.begin_chat();
                None
            }
            (WidgetId::Reply, _) if left => self.begin_reply(),
            (WidgetId::Chapter, _) if left => self.open_chapters(),
            (WidgetId::DetailPage(key), _) if left => self.handle_key(*key),
            (
                WidgetId::DetailBody | WidgetId::Chapter | WidgetId::DetailPage(KeyCode::Char('x')),
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown,
            ) => {
                self.detail_reader
                    .wheel(if event.kind == MouseEventKind::ScrollDown {
                        1
                    } else {
                        -1
                    });
                None
            }
            (
                WidgetId::Sessions
                | WidgetId::Session(..)
                | WidgetId::Pages
                | WidgetId::Page(..)
                | WidgetId::PageBody,
                MouseEventKind::ScrollUp,
            ) => self.handle_key(KeyCode::Up),
            (
                WidgetId::Sessions
                | WidgetId::Session(..)
                | WidgetId::Pages
                | WidgetId::Page(..)
                | WidgetId::PageBody,
                MouseEventKind::ScrollDown,
            ) => self.handle_key(KeyCode::Down),
            (
                WidgetId::Session(host, id),
                MouseEventKind::Down(MouseButton::Left | MouseButton::Right),
            ) => {
                if !self.select_session(host, id) {
                    return None;
                }
                if left {
                    self.open_session_detail();
                    None
                } else {
                    self.handle_key(KeyCode::Char('.'))
                }
            }
            (WidgetId::Page(id, owner), _) if left => {
                self.page_selection = self
                    .workspace_pages
                    .iter()
                    .position(|p| p.id == *id && p.plugin_id == *owner)?;
                self.handle_key(KeyCode::Enter)
            }
            (WidgetId::KeepAwake, _) if left => self.handle_key(KeyCode::F(12)),
            (WidgetId::NewPrompt, _) if left => self.handle_key(KeyCode::Char('n')),
            (WidgetId::Search, _) if left => self.handle_key(KeyCode::Char('/')),
            (WidgetId::RexPane, _) if left => self.handle_key(KeyCode::Char('o')),
            (WidgetId::Back, _) if left => {
                self.detail_reader.clear();
                self.handle_key(KeyCode::Esc)
            }
            (WidgetId::Tab(key), _) if left => self.handle_key(KeyCode::Char(*key)),
            _ => None,
        }
    }
}
