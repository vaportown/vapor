// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Mouse targets are registered by the widgets that actually drew the current frame.
use crate::{
    TuiAction, TuiState,
    scroll::{self, Pane},
};
use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use vapor_app_core::{InputMode, WorkspaceTab as Tab};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WidgetId {
    Browser(crate::app::panel::browser::Target),
    ShowKeys,
    CloseKeys,
    Overlay,
    Sessions,
    MenuItem(usize),
    Archive,
    PoolRow(crate::ActivePane, usize),
    Pool(crate::ActivePane),
    Mission(String, String, u64),
    WorkMission(crate::app::work_list::Target),
    WorkSession(
        crate::app::work_list::Target,
        Box<crate::app::SessionSource>,
    ),
    Thread(String),
    FocusThread,
    Lifecycle,
    Tab(char),
    AppKey(KeyCode),
    MissionKey(KeyCode),
    KeptChoice(usize),
    MissionJump(Box<crate::app::mission_jump::Jump>),
    AppRow(usize),
    Pages,
    Session(Option<vapor_proto::HostId>, String),
    DetailBody,
    Chapter,
    Reply,
    Chat,
    Original,
    ChapterTurn(usize),
    RetryOriginal(std::sync::Arc<vapor_proto::chapters::TurnQuery>),
    Attachment(KeyCode, String),
    Panel(crate::app::panel::Control),
    DetailPage(KeyCode),
    ReadingChip(
        KeyCode,
        std::sync::Arc<vapor_proto::chapters::TurnQuery>,
        usize,
    ),
    Page(String, String),
    FocusDetail,
    NewPrompt,
    Search,
    RexPane,
    OpenCode,
    Back,
    KeepAwake,
    PageBody,
}

/// A tap must never become text or a command for the next keyboard owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyboardOwner {
    Workspace,
    Reply,
    Panel,
    PanelInput,
    NestedReader,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FrameCtx {
    pub keyboard: Option<KeyboardOwner>,
    pub shortcuts: Vec<&'static str>,
    pub grid_columns: usize,
    pub side_by_side: bool,
    pub app_choice: Option<crate::app::panel::Control>,
    pub panel: Option<Rect>,
    pub views: Vec<crate::scroll::Viewport>,
    pub attachment: Option<Rect>,
    pub file: Option<Rect>,
    pub reader_confirmation: std::sync::Weak<()>,
    pub music_take: std::sync::Weak<()>,
    regions: Vec<(Rect, WidgetId)>,
    pub session_icons: Vec<(Rect, String)>,
    pub provider_marks: Vec<crate::provider_marks::Mark>,
}

impl FrameCtx {
    pub fn clear(&mut self) {
        self.keyboard = None;
        self.shortcuts.clear();
        self.grid_columns = 0;
        self.side_by_side = false;
        self.app_choice = None;
        self.views.clear();
        self.panel = None;
        self.attachment = None;
        self.file = None;
        self.reader_confirmation = std::sync::Weak::new();
        self.music_take = std::sync::Weak::new();
        self.regions.clear();
        self.session_icons.clear();
        self.provider_marks.clear();
    }

    pub fn record(&mut self, area: Rect, id: WidgetId) {
        if !area.is_empty() {
            self.regions.push((area, id));
        }
    }

    pub(crate) fn contains(&self, target: &WidgetId) -> bool {
        self.regions.iter().any(|(_, id)| id == target)
    }

    pub(crate) fn mission_jump(&self) -> Option<&crate::app::mission_jump::Jump> {
        self.regions.iter().find_map(|(_, id)| match id {
            WidgetId::MissionJump(jump) => Some(jump.as_ref()),
            _ => None,
        })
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
    pub(crate) fn panel_blocks_detail(&self) -> bool {
        matches!(
            self.frame.borrow().keyboard,
            Some(KeyboardOwner::PanelInput | KeyboardOwner::NestedReader)
        )
    }

    /// An editor consumes a tap outside its field. A browsing panel can
    /// release focus and follow the button, but owns the navigation keys.
    pub(crate) fn detail_buttons(&self) -> bool {
        self.editor == InputMode::Normal && !self.replying() && !self.panel_blocks_detail()
    }

    pub(crate) fn detail_shortcuts(&self) -> bool {
        matches!(
            self.frame.borrow().keyboard,
            None | Some(KeyboardOwner::Workspace)
        )
    }

    pub(crate) fn keyboard_owner(&self) -> KeyboardOwner {
        if self.replying() {
            KeyboardOwner::Reply
        } else if !self.panel_focused() {
            KeyboardOwner::Workspace
        } else if self.editing_tabs() || self.editing_reader() {
            KeyboardOwner::PanelInput
        } else if self.returns_to_panel() {
            KeyboardOwner::NestedReader
        } else {
            KeyboardOwner::Panel
        }
    }

    pub(crate) fn record(&self, area: Rect, id: WidgetId) {
        self.frame.borrow_mut().record(area, id);
    }

    pub(crate) fn hovered(&self, target: &WidgetId) -> bool {
        self.hover.as_ref() == Some(target)
    }

    // spec[impl ui.action.gesture]
    fn rail(&mut self, event: MouseEvent) -> bool {
        let grab = match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag = self
                    .frame
                    .borrow()
                    .views
                    .iter()
                    .rev()
                    .filter(|view| match self.editor {
                        InputMode::ContextMenu => view.pane == Pane::Menu,
                        InputMode::Normal => view.pane != Pane::Menu,
                        _ => false,
                    })
                    .find_map(|v| v.grab(event.column, event.row));
                self.drag
            }
            MouseEventKind::Drag(MouseButton::Left) => self.drag,
            _ => return false,
        };
        let Some(grab) = grab else { return false };
        if let Some(view) = self.viewport(grab.pane)
            && let Some(first) = view.seek(grab, event.row)
        {
            if first == view.first {
                return true;
            }
            // Keep the list and its selected row together. Readers store
            // the top offset directly.
            let target = if let Some(list) = self.lists.for_pane(view.pane) {
                list.set(first);
                if first == view.last {
                    view.count.saturating_sub(1)
                } else if view.pane == Pane::Sessions {
                    // A different section or summary can change the number
                    // of visible cards. Only the destination band is known.
                    first
                } else if first > 0 {
                    first.saturating_add(view.visible.saturating_sub(1))
                } else {
                    0
                }
            } else {
                first
            };
            self.seek(view.pane, target);
        } else {
            self.drag = None;
        }
        true
    }

    fn wheel(
        &mut self,
        event: MouseEvent,
        key: KeyCode,
        target: Option<WidgetId>,
    ) -> Option<TuiAction> {
        if let Some(page) = &mut self.apps
            && page.wheel_info(event, key)
        {
            return None;
        }
        if self.reviewing_mission() || self.apps.is_some() || self.chapters.is_some() {
            return self.handle_key(key);
        }
        if self.editing_reader() {
            self.edit_reading_key(key, crossterm::event::KeyModifiers::empty());
            return None;
        }
        if self.editor == InputMode::Composer {
            self.composer.wheel(&self.draft, key);
            return None;
        }
        if self.editor == InputMode::ContextMenu {
            self.step_list(Pane::Menu, key);
            self.menu_selection = scroll::position(
                key,
                self.menu_selection,
                crate::workspace::menu_items(self).len().saturating_sub(1),
                self.visible(Pane::Menu),
            )?;
            return None;
        }
        if self.editor == InputMode::Search {
            self.session_page(key);
            return None;
        }
        if self.replying() && matches!(target, Some(WidgetId::Reply | WidgetId::Chat)) {
            self.scroll_reply(key);
            return None;
        }
        if !self.replying()
            && self
                .frame
                .borrow()
                .panel
                .is_some_and(|area| area.contains(Position::new(event.column, event.row)))
        {
            return self.panel_wheel(key);
        }
        match self.workspace {
            Tab::Sessions => {
                if !self.replying()
                    && matches!(
                        target,
                        Some(WidgetId::Session(..) | WidgetId::Sessions | WidgetId::WorkMission(_))
                    )
                {
                    self.session_page(key);
                } else if self.viewport(Pane::Original).is_some() {
                    return self.original_key(key);
                } else if self.viewport(Pane::Detail).is_some() {
                    self.detail_reader
                        .wheel(if key == KeyCode::Up { -1 } else { 1 });
                } else if !self.replying() && self.viewport(Pane::Sessions).is_some() {
                    self.session_page(key);
                }
                None
            }
            Tab::Pool => {
                if let Some(WidgetId::Pool(pane) | WidgetId::PoolRow(pane, _)) = target {
                    self.active_pane = pane;
                }
                self.scroll_workspace(key)
            }
            Tab::Forum if self.forum_thread.is_none() && self.forum_index.scrollable() => {
                self.forum_index.reading.set(true);
                self.forum_index.handle(key);
                None
            }
            Tab::Plugins => {
                match target {
                    Some(WidgetId::Lifecycle) => self.lifecycle_focused = true,
                    Some(WidgetId::Pages | WidgetId::Page(..)) => self.lifecycle_focused = false,
                    _ => {}
                }
                self.scroll_workspace(key)
            }
            _ => self.scroll_workspace(key),
        }
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> Option<TuiAction> {
        if self.returning_from_guide.get() {
            return None;
        }
        if !matches!(event.kind, MouseEventKind::Drag(MouseButton::Left)) {
            self.drag = None;
        }
        // Modified gestures belong to terminal selection and native hyperlinks.
        if !event.modifiers.is_empty() {
            return None;
        }
        if let Some(open) = &mut self.workflows {
            open.mouse(event);
            return None;
        }
        let target = self.frame.borrow().target(event.column, event.row).cloned();
        if matches!(event.kind, MouseEventKind::Moved) {
            self.hover = target;
            return None;
        }
        let left = event.kind == MouseEventKind::Down(MouseButton::Left);
        if left
            && self
                .frame
                .borrow()
                .keyboard
                .is_some_and(|owner| owner != self.keyboard_owner())
        {
            return None;
        }
        if let Some(WidgetId::Browser(control)) = &target
            && left
        {
            self.browser_click(control);
            return None;
        }
        if self.browser_expanded() {
            return scroll::wheel(event).and_then(|key| self.handle_key(key));
        }
        if self.reading_full_forum() {
            use crate::app::panel::Control;
            if left && let Some(WidgetId::Panel(control)) = target {
                return match control {
                    Control::FullForum(key) => self.handle_key(key),
                    Control::Citation(..) => self.panel_control(control),
                    _ => None,
                };
            }
            return scroll::wheel(event).and_then(|key| self.handle_key(key));
        }
        if self.guide.is_some() {
            if left && target == Some(WidgetId::CloseKeys) {
                return self.handle_key(KeyCode::Esc);
            }
            if let Some(key) = scroll::wheel(event) {
                return self.handle_key(key);
            }
            self.rail(event);
            return None;
        }
        if left && target == Some(WidgetId::ShowKeys) && self.can_show_keys() {
            return self.handle_key(KeyCode::Char('?'));
        }
        if let Some(key) = scroll::wheel(event) {
            return self.wheel(event, key, target);
        }
        if !self.replying()
            && !self.reviewing_mission()
            && !self.editing_reader()
            && self.apps.is_none()
            && self.rail(event)
        {
            return None;
        }
        if left && !self.reviewing_mission() && target == Some(WidgetId::MissionKey(KeyCode::F(8)))
        {
            return self.handle_key(KeyCode::F(8));
        }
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
                (Some(WidgetId::KeptChoice(index)), _) if left => {
                    self.choose_kept(index);
                    None
                }
                (Some(WidgetId::MissionKey(KeyCode::Char('s'))), _) if left => self
                    .handle_modified_key(
                        KeyCode::Char('s'),
                        crossterm::event::KeyModifiers::CONTROL,
                    ),
                (Some(WidgetId::MissionKey(key)), _) if left => self.handle_key(key),
                _ => None,
            };
        }
        if let Some(page) = &mut self.apps {
            let key = match (target, event.kind) {
                (Some(WidgetId::AppKey(key)), _) if left => key,
                (Some(WidgetId::AppRow(index)), _) if left => page.select(index)?,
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
                    (Some(WidgetId::Overlay), _) => {}
                    (_, MouseEventKind::Down(MouseButton::Left)) => {
                        return self.handle_key(KeyCode::Esc);
                    }
                    _ => {}
                }
            }
            return None;
        }
        let target = target?;
        if self.editing_reader()
            && !matches!(&target, WidgetId::Panel(control) if self.reader_control_allowed(control))
        {
            return None;
        }
        // Check the panel's current focus before an outside click can release it.
        if left && target == WidgetId::FocusDetail {
            if self.keyboard_owner() == KeyboardOwner::Panel {
                self.panel_key(KeyCode::Char('v'));
            }
            return None;
        }
        if left && let WidgetId::MissionJump(jump) = &target {
            return self.follow_mission_jump(jump);
        }
        if left && !matches!(target, WidgetId::Panel(_)) && self.panel_focused() {
            self.panel_key(KeyCode::Char('v'));
        }
        match (&target, event.kind) {
            (WidgetId::Panel(control), _) if left => self.panel_control(control.clone()),
            (WidgetId::PoolRow(pane, index), _) if left && self.workspace == Tab::Pool => {
                self.active_pane = *pane;
                self.status_message = None;
                match pane {
                    crate::ActivePane::Pool if *index < self.snapshot.accounts.len() => {
                        self.selected_account = *index
                    }
                    crate::ActivePane::Sessions if *index < self.snapshot.leases.len() => {
                        self.selected_session = *index
                    }
                    _ => {}
                }
                None
            }
            (WidgetId::Mission(host, id, revision), _)
                if left && self.workspace == Tab::Missions && !self.mission_detail =>
            {
                self.mission_selection = self
                    .missions
                    .iter()
                    .position(|m| m.id == *id && m.host == *host && m.revision == *revision)?;
                self.handle_key(KeyCode::Enter)
            }
            (WidgetId::FocusThread, _)
                if left && self.workspace == Tab::Forum && self.forum_index.reading.get() =>
            {
                self.handle_key(KeyCode::Tab)
            }
            (WidgetId::Thread(id), _)
                if left && self.workspace == Tab::Forum && self.forum_thread.is_none() =>
            {
                self.forum_selection = self
                    .forum_threads()
                    .iter()
                    .position(|item| item.id == *id)?;
                self.forum_index.reading.set(false);
                self.forum_index.can_open.set(true);
                self.handle_key(KeyCode::Enter)
            }
            (WidgetId::Lifecycle, _) if left && self.workspace == Tab::Plugins => {
                if let Some(view) = self.viewport(Pane::Lifecycle) {
                    self.seek(
                        Pane::Lifecycle,
                        view.first + usize::from(event.row.saturating_sub(view.area.y)),
                    );
                }
                None
            }
            (
                WidgetId::MissionKey(
                    key @ (KeyCode::Char('x' | '[' | ']' | 'c' | 'i') | KeyCode::Enter),
                ),
                _,
            ) if left
                && self.workspace == vapor_app_core::WorkspaceTab::Missions
                && self.mission_detail =>
            {
                self.handle_key(*key)
            }
            (WidgetId::RetryOriginal(query), _) if left => self.retry_original(query),
            (WidgetId::Attachment(key, id), _) if left => self.attachment_click(*key, id),
            (WidgetId::Chat, _) if left => {
                self.begin_chat();
                None
            }
            (WidgetId::WorkSession(target, source), _)
                if left && self.workspace == Tab::Sessions =>
            {
                if self
                    .kept_session()
                    .is_some_and(|(row, task)| row == *target && task == **source)
                {
                    self.jump_from_kept();
                }
                None
            }
            (WidgetId::WorkMission(target), _) if left && self.workspace == Tab::Sessions => {
                if self.select_work_mission(target) {
                    self.open_work_mission()
                } else {
                    None
                }
            }
            (WidgetId::Reply, _) if left => self.begin_reply(),
            (WidgetId::Chapter, _) if left => self.open_chapters(),
            (WidgetId::ChapterTurn(index), _) if left => self.open_chapter_turn(*index),
            (WidgetId::ReadingChip(key, query, index), _) if left => {
                self.click_reading_chip(*key, query, *index)
            }
            (WidgetId::DetailPage(key), _) if left => self.handle_key(*key),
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
                self.lifecycle_focused = false;
                self.page_selection = self
                    .workspace_pages
                    .iter()
                    .position(|p| p.id == *id && p.plugin_id == *owner)?;
                self.handle_key(KeyCode::Enter)
            }
            (WidgetId::KeepAwake, _) if left => self.handle_key(KeyCode::F(12)),
            (WidgetId::NewPrompt, _) if left => self.handle_key(KeyCode::Char('n')),
            (WidgetId::Search, _) if left => self.handle_key(KeyCode::Char('/')),
            (WidgetId::Archive, _) if left => self.handle_key(KeyCode::Char('a')),
            (WidgetId::OpenCode, _)
                if left && self.workspace == vapor_app_core::WorkspaceTab::Pool =>
            {
                self.handle_key(KeyCode::Char('o'))
            }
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
