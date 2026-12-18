// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Per-conversation tabs. The host owns the order and titles. Selecting,
//! resizing or folding a tab is personal and must never overwrite host edits.

pub mod browser;
mod citations;
pub(crate) use citations::Citations;
pub mod files;
pub mod find;
pub mod illustration;
pub mod music;
mod picker;
mod proposal;
pub mod reader;
#[cfg(test)]
mod tests;
mod thread;
mod title;
use super::{SessionSource, TuiAction, TuiState};
use crate::{forum_panel::clean, local_apps::AppsPage, pointer::WidgetId, scroll, ui::color};
use crossterm::event::KeyCode as Key;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::Paragraph,
};
use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};
use thread::{Step, ThreadPages};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::{
    ViewListItem, ViewNode, ViewportClass,
    panel::{App, Kind, Panel, Subject, Tab},
    surface,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Browser(Box<browser::Query>),
    ForumImage(Box<illustration::Query>),
    Files(files::Request),
    Reader(reader::Query),
    Read(Subject),
    Set(Panel),
    Search(find::Query),
    Post {
        project: String,
        thread: String,
        start: vapor_proto::ForumPageCursor,
    },
    Forum {
        project: String,
        thread: Option<String>,
        start: Option<vapor_proto::ForumPageCursor>,
    },
}

pub enum Answer {
    Browser(Box<browser::Answer>),
    ForumImage(illustration::Answer),
    Files(files::Answer),
    Reader(reader::Answer),
    Panel(Panel),
    Forum(ViewNode),
    Matches(vapor_proto::search::ForumMatches),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    Add,
    Rename(String, u64),
    TitleKey(Key),
    ReturnToTurn,
    Toggle,
    Taller,
    Shorter,
    Choose(usize),
    Installed(String),
    Library,
    ReloadApps,
    Switch(String),
    Thread(String),
    Result(String),
    ForumBody,
    FullForum(Key),
    Citation(Key, citations::Citation),
    ResultCitation(Key, citations::Citation),
    FindKey(Key),
    Docs,
    Custom,
    Proposal(Box<(Subject, u64, Tab)>, bool),
    ReadKey(Key),
    NoteDetails,
    EditLink,
    ReadRow(usize),
    File(String),
    SaveFile,
    OpenFile,
    RetryFile,
    Music(music::Action),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Owner {
    subject: Subject,
    session: Option<SessionSource>,
    project: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Shared {
    owner: Option<Owner>,
    panel: Option<Panel>,
    // One temporary reader. Its tabs never participate in edits to the host panel.
    return_to_turn: Option<Box<Shared>>,
    result_link: Option<citations::Citation>,
    pending: Option<Arc<Request>>,
    next: Option<Request>,
    refresh: Option<Instant>,
    selected: usize,
    title: Option<Box<title::Title>>,
    picker: Option<picker::Picker>,
    proposal: Option<Box<proposal::Proposal>>,
    picker_list: PanelList,
    focused: bool,
    collapsed: bool,
    height: Option<u16>,
    visible: Cell<usize>,
    content_offset: Cell<usize>,
    error: Option<&'static str>,
    browser: browser::View,
    forum: Forum,
    files: files::Files,
    reader: reader::Reader,
    music: music::Music,
    custom: Option<Box<AppsPage>>,
    custom_refresh: Option<Box<AppsPage>>,
}

#[derive(Clone, Debug, Default)]
struct Forum {
    find: find::Finder,
    rows: Vec<ViewListItem>,
    selected: usize,
    list: PanelList,
    thread: Option<ThreadPages>,
    returning: Option<String>,
    loaded: bool,
}

// A toolbar, excerpt or two-line result changes how many entries fit.
// Keep that measurement with its list while another view covers it.
#[derive(Clone, Debug, Default)]
struct PanelList {
    first: scroll::ListOffset,
    painted: Cell<usize>,
    visible: Cell<usize>,
}

impl PanelList {
    fn at_edge(&self, key: Key, wheel: bool, selected: usize, count: usize) -> bool {
        // Key repeats and wheel events can share one frame. Keep the final
        // screen visible for a paint before leaving this host batch.
        if self.visible.get() > 0
            && self.first.get() != self.painted.get()
            && (wheel || scroll::page_key(key))
        {
            return false;
        }
        self.first
            .at_edge(key, wheel, selected, count, self.visible.get())
    }

    fn reveal(&self, selected: usize, count: usize, visible: usize) -> usize {
        self.visible.set(visible);
        let first = self.first.reveal(selected, count, visible);
        self.painted.set(first);
        first
    }

    fn navigate(&self, key: Key, wheel: bool, selected: usize, count: usize) -> Option<usize> {
        let visible = self.visible.get();
        if wheel || scroll::page_key(key) {
            self.first.step(key, count, visible);
        }
        scroll::position(key, selected, count.saturating_sub(1), visible)
    }
}

// spec[impl app.panel.built-ins+2]
const APPS: [(App, &str, &str); 7] = [
    (App::Forum, "◉", "Forum"),
    (App::Browser, "◎", "Browser"),
    (App::Music, "♫", "Music"),
    (App::Links, "↗", "Links"),
    (App::Notes, "✎", "Notes"),
    (App::Files, "▤", "Files"),
    (App::Custom, "◇", "Custom apps"),
];

impl Shared {
    fn draw_content(&self, frame: &mut Frame, body: Rect, lines: Vec<Line<'_>>) {
        let text = crate::wrapped::Wrapped::new(lines.into(), body.width);
        let rows = usize::from(body.height);
        self.visible.set(rows.max(1));
        let first = self
            .content_offset
            .get()
            .min(text.rows.saturating_sub(rows));
        self.content_offset.set(first);
        text.draw(frame, body, first);
    }

    fn active(&self) -> Option<&Tab> {
        self.panel.as_ref()?.tabs.get(self.selected)
    }

    fn empty(&self) -> bool {
        self.picker.is_none() && self.panel.as_ref().is_some_and(|page| page.tabs.is_empty())
    }

    fn changing_tabs(&self) -> bool {
        matches!(self.pending.as_deref(), Some(Request::Set(_)))
            || matches!(self.next, Some(Request::Set(_)))
    }

    fn forum_request(&self) -> Option<&Request> {
        [self.next.as_ref(), self.pending.as_deref()]
            .into_iter()
            .flatten()
            .find(|q| matches!(q, Request::Forum { .. }))
    }

    fn load_forum(&mut self, thread: Option<String>) {
        let Some(owner) = &self.owner else { return };
        if self.changing_tabs() {
            return;
        }
        if matches!(self.pending.as_deref(), Some(Request::Forum { .. })) {
            self.pending = None;
        }
        let returning = thread.clone().or_else(|| self.forum.returning.take());
        self.forum = Forum {
            list: std::mem::take(&mut self.forum.list),
            returning,
            ..Default::default()
        };
        if owner.project.is_empty() || owner.project == "*" {
            self.error = Some("Choose a project for Forum");
            return;
        }
        self.next = Some(Request::Forum {
            project: owner.project.clone(),
            thread,
            start: None,
        });
    }

    fn show(&mut self, index: usize) {
        self.close_browser();
        self.proposal = None;
        self.picker = None;
        self.title = None;
        self.selected = index;
        self.error = None;
        self.forum = Forum::default();
        self.clear_custom();
        self.files = files::Files::default();
        self.content_offset.set(0);
        self.music = music::Music::default();
        self.reader = reader::Reader::default();
        if matches!(
            self.pending.as_deref(),
            Some(
                Request::ForumImage(_)
                    | Request::Forum { .. }
                    | Request::Search(_)
                    | Request::Post { .. }
                    | Request::Files(_)
                    | Request::Reader(_)
            )
        ) {
            self.pending = None;
        }
        if matches!(
            self.next,
            Some(
                Request::ForumImage(_)
                    | Request::Forum { .. }
                    | Request::Search(_)
                    | Request::Post { .. }
                    | Request::Files(_)
                    | Request::Reader(_)
            )
        ) {
            self.next = None;
        }
        if let Some(tab) = self.active()
            && tab.app == App::Forum
        {
            self.load_forum(tab.target.clone());
        } else if let Some(tab) = self
            .active()
            .filter(|tab| matches!(tab.app, App::Links | App::Notes))
        {
            self.read_tab(tab.app, tab.target.clone());
        } else if self.active().is_some_and(|tab| tab.app == App::Music) {
            self.music_action(music::Action::Preview);
        } else if let Some(tab) = self.active().filter(|tab| tab.app == App::Files) {
            let req = tab
                .target
                .clone()
                .map_or(files::Request::List { after: None }, |id| {
                    files::Request::Read {
                        id,
                        action: files::Action::Preview,
                    }
                });
            self.request_file(req);
        }
    }

    fn clear_custom(&mut self) {
        self.custom = None;
        self.custom_refresh = None;
    }

    fn installed_target(&self) -> Option<&str> {
        if self.collapsed || self.picker.is_some() || self.draft().is_some() {
            return None;
        }
        self.active()
            .filter(|tab| tab.app == App::Custom)?
            .target
            .as_deref()
    }

    fn receive(&mut self, panel: Panel, after_edit: bool, replying: bool) {
        if self.browser.changed(&panel) {
            self.close_browser();
        }
        let previous = self.active().cloned();
        let focus = if after_edit
            || (!self.focused
                && !replying
                && !self.reader.editing()
                && !self.forum.find.editing()
                && self.panel.as_ref().is_none_or(|p| p.focus != panel.focus))
        {
            panel.focus.as_ref()
        } else {
            None
        };
        let find = |id: &String| panel.tabs.iter().position(|t| t.id == *id);
        let index = focus
            .and_then(find)
            .or_else(|| previous.as_ref().and_then(|tab| find(&tab.id)))
            .unwrap_or_else(|| self.selected.min(panel.tabs.len().saturating_sub(1)));
        self.selected = index;
        self.error = None;
        self.panel = Some(panel);
        if after_edit
            || !matches!((previous.as_ref(),self.active()),(Some(a),Some(b)) if a.id==b.id && a.app==b.app && a.target==b.target)
        {
            self.show(index);
        }
    }

    pub(super) fn restore_turn(&mut self) {
        if let Some(previous) = self.return_to_turn.take() {
            *self = *previous;
        }
    }

    fn edit(&mut self, change: impl FnOnce(&mut Panel, usize)) {
        if self.return_to_turn.is_some() {
            return;
        }
        let Some(mut next) = self.panel.clone() else {
            return;
        };
        if self.changing_tabs() {
            return;
        }
        self.pending = None;
        change(&mut next, self.selected);
        if next.valid() {
            self.next = Some(Request::Set(next));
        } else {
            self.error = Some("Close a tab before adding another");
        }
    }

    fn add_app(&mut self, app: App, name: &str, target: Option<String>) {
        self.edit(|panel, _| {
            if target.is_some()
                && let Some(tab) = panel
                    .tabs
                    .iter_mut()
                    .find(|t| t.app == app && t.target == target)
            {
                tab.pinned = true;
                panel.focus = Some(tab.id.clone());
                return;
            }
            // A tab identity must never be reused for another tab on retry.
            let id = format!("ui-{}-{}", panel.revision, panel.tabs.len());
            panel.tabs.push(Tab {
                id: id.clone(),
                title: name.into(),
                app,
                target,
                pinned: true,
            });
            panel.focus = Some(id);
        });
    }

    fn expanded_height(&self) -> u16 {
        if self.reader.showing_note_details() {
            self.height.unwrap_or(10).max(5)
        } else if self.reader.reviewing() {
            self.height.unwrap_or(9).max(5)
        } else {
            // Keep a line of text between a reader's title and actions.
            // An editor also needs a visible input above the save control.
            let minimum = if self.reader.editing() {
                6
            } else if self
                .active()
                .is_some_and(|t| matches!(t.app, App::Files | App::Links | App::Notes))
            {
                5
            } else {
                4
            };
            self.height.unwrap_or(7).max(minimum)
        }
    }

    fn adjust(&mut self, delta: i16) {
        self.collapsed = false;
        self.height = Some(
            self.expanded_height()
                .saturating_add_signed(delta)
                .clamp(4, 128),
        );
    }
}

impl TuiState {
    fn panel_owner(&self) -> Option<Owner> {
        if self.editor != InputMode::Normal
            || self.workflows.is_some()
            || self.chapters.is_some()
            || self.apps.is_some()
        {
            return None;
        }
        let (kind, id, host, session, project) = match self.workspace {
            WorkspaceTab::Sessions
                if self.detail_open || self.sessions.viewport == ViewportClass::Regular =>
            {
                let task = self.selected_task()?;
                (
                    Kind::Session,
                    &task.id,
                    &task.host_id.as_ref()?.0,
                    Some(SessionSource::capture(task)),
                    &task.project,
                )
            }
            WorkspaceTab::Missions if self.mission_detail => {
                let m = self.missions.get(self.mission_selection)?;
                (Kind::Mission, &m.id, &m.host, None, &m.brief.project)
            }
            _ => return None,
        };
        let subject = Subject {
            host_id: host.clone(),
            kind,
            id: id.clone(),
        };
        subject.valid().then(|| Owner {
            subject,
            session,
            project: project.clone(),
        })
    }

    pub(super) fn can_open_reading_chip(&self) -> bool {
        !self.panel.focused && self.can_suspend_panel()
    }

    fn can_suspend_panel(&self) -> bool {
        self.panel_ready_for_reference()
            && self.panel.proposal.is_none()
            && self.panel.picker.is_none()
            && matches!(self.panel.pending.as_deref(), None | Some(Request::Read(_)))
            && self.panel.next.is_none()
    }

    fn panel_ready_for_reference(&self) -> bool {
        self.owns_panel()
            && self.panel.title.is_none()
            && self.panel.return_to_turn.is_none()
            && self.panel.panel.is_some()
            && !self.panel.reader.editing()
            && !self.panel.forum.find.editing()
            && !self.panel.changing_tabs()
    }

    pub(super) fn can_pin_reference(&self) -> bool {
        self.panel_ready_for_reference()
    }

    // spec[impl files.preview.panel]
    pub(super) fn pin_referenced_file(&mut self, file: String) {
        if !self.can_pin_reference() {
            return;
        }
        let shared = &mut self.panel;
        shared.collapsed = false;
        shared.focused = true;
        shared.picker = None;
        shared.edit(|panel, _| {
            if let Some(tab) = panel
                .tabs
                .iter_mut()
                .find(|tab| tab.app == App::Files && tab.target.as_ref() == Some(&file))
            {
                tab.pinned = true;
                panel.focus = Some(tab.id.clone());
                return;
            }
            let id = format!("ui-{}-{}", panel.revision, panel.tabs.len());
            panel.tabs.push(Tab {
                id: id.clone(),
                app: App::Files,
                title: "Files".into(),
                target: Some(file),
                pinned: true,
            });
            panel.focus = Some(id);
        });
    }

    pub(super) fn owns_panel(&self) -> bool {
        self.panel.owner.is_some()
            && self.panel.owner == self.panel_owner()
            && self.result_link_current()
    }

    pub(crate) fn collect_custom_app(&mut self, wait: bool) {
        // Give a fast lookup one frame to finish. A stalled worker must
        // replace the previous records with the loading state as well.
        if let Some(next) = self.panel.custom_refresh.take() {
            self.panel.custom = Some(next);
        }
        if let Some(page) = self.panel.custom.as_mut()
            && self.apps_worker.collect_page(page, wait)
        {
            self.frame.borrow_mut().clear();
        }
    }

    pub fn panel_request(&mut self, now: Instant, allowed: bool) -> Option<Arc<Request>> {
        self.panel.expire_browser(now);
        self.recheck_result_link();
        let owner = allowed.then(|| self.panel_owner()).flatten();
        let panel = &mut self.panel;
        if panel.owner != owner {
            if panel.picker.is_some() {
                self.frame.borrow_mut().clear();
            }
            *panel = Shared {
                owner,
                ..Default::default()
            };
        }
        let already_open = panel.custom.is_some();
        if !already_open
            && let Some(dir) = &self.apps_directory
            && let Some(target) = panel.installed_target()
        {
            panel.custom = Some(Box::new(AppsPage::from_tab(
                dir.clone(),
                target.to_owned(),
                &mut self.apps_worker,
            )));
        }
        self.collect_custom_app(false);
        let panel = &mut self.panel;
        if panel.owner.is_none() || panel.pending.is_some() {
            return None;
        }
        let request = if let Some(next) = panel.next.take() {
            next
        } else if let Some(check) = panel.browser.recheck(now) {
            check
        } else if panel.title.is_some() {
            return None;
        } else if let Some(refresh) = panel.take_link_refresh() {
            refresh
        } else if panel.return_to_turn.is_some() {
            if panel.refresh.is_some_and(|at| now < at) {
                return None;
            }
            panel.refresh = Some(now + Duration::from_secs(5));
            panel.refresh_reading();
            panel.next.take()?
        } else if !panel.reader.editing()
            && !panel.forum.find.editing()
            && panel.refresh.is_none_or(|at| now >= at)
        {
            panel.refresh = Some(now + Duration::from_secs(5));
            Request::Read(panel.owner.as_ref()?.subject.clone())
        } else {
            return None;
        };
        // Another window may edit or remove a private installation without
        // changing the shared panel revision. Recheck on the same read cadence.
        if already_open
            && matches!(request, Request::Read(_))
            && panel.custom.as_ref().is_some_and(|p| !p.waiting())
            && let Some(dir) = &self.apps_directory
            && let Some(target) = panel.installed_target()
        {
            panel.custom_refresh = Some(Box::new(AppsPage::from_tab(
                dir.clone(),
                target.to_owned(),
                &mut self.apps_worker,
            )));
        }
        let request = Arc::new(request);
        panel.pending = Some(Arc::clone(&request));
        Some(request)
    }

    pub fn finish_panel(&mut self, request: &Arc<Request>, response: Option<Answer>) {
        let replying = self.replying();
        if !self.owns_panel()
            || !self
                .panel
                .pending
                .as_ref()
                .is_some_and(|q| Arc::ptr_eq(q, request))
        {
            return;
        }
        if let (Request::Read(_), Some(Answer::Panel(page))) = (&**request, &response) {
            self.check_proposal(page);
        }
        let panel = &mut self.panel;
        panel.pending = None;
        let owner = panel.owner.as_ref().unwrap();
        match (&**request, response) {
            (Request::Browser(query), reply) => {
                let answer = match reply {
                    Some(Answer::Browser(data)) => Some(*data),
                    _ => None,
                };
                panel.browser.receive(query, answer, &self.tasks);
            }
            (Request::ForumImage(query), result) => self.finish_forum_image(query, result),
            (Request::Search(_) | Request::Post { .. }, result) => {
                panel.forum.find.finish(request, result)
            }
            (Request::Reader(q), result) => panel.receive_reading(
                q,
                match result {
                    Some(Answer::Reader(data)) => Some(data),
                    _ => None,
                },
            ),
            (Request::Files(files::Request::Music(q)), answer) => panel.finish_music(q, answer),
            (Request::Files(req), answer) => {
                if !answer.is_some_and(|result| match result {
                    Answer::Files(data) => panel.files.receive(req, data),
                    _ => false,
                }) {
                    panel.files = files::Files::unavailable();
                }
            }
            (Request::Read(_) | Request::Set(_), Some(Answer::Panel(page)))
                if page.subject == owner.subject
                    && page.valid()
                    && panel
                        .panel
                        .as_ref()
                        .is_none_or(|old| page.revision >= old.revision)
                    && !matches!(&**request,Request::Set(edit) if page.revision<=edit.revision) =>
            {
                let renaming = panel.title.is_some();
                panel.receive(
                    page,
                    !renaming && matches!(&**request, Request::Set(_)),
                    replying,
                );
                if renaming {
                    panel.check_title();
                } else {
                    panel.refresh_reading();
                }
            }
            (Request::Set(_), _) if panel.title.is_some() => panel.check_saved_title(),
            (
                Request::Forum {
                    project,
                    thread: None,
                    start: None,
                },
                Some(Answer::Forum(ViewNode::SectionList { sections })),
            ) if project == &owner.project => {
                panel.forum.rows = sections
                    .into_iter()
                    .find(|s| s.id == "threads")
                    .map(|s| s.items)
                    .unwrap_or_default();
                panel.forum.selected = panel
                    .forum
                    .returning
                    .take()
                    .and_then(|id| panel.forum.rows.iter().position(|row| row.id == id))
                    .unwrap_or_default();
                panel.forum.loaded = true;
            }
            (
                Request::Forum {
                    project,
                    thread,
                    start,
                },
                response,
            ) => {
                if let (Some(id), Some(Answer::Forum(node))) = (thread, response)
                    && project == &owner.project
                    && ThreadPages::receive(&mut panel.forum.thread, id, start.as_ref(), node)
                {
                    panel.forum.loaded = true;
                } else {
                    panel.forum = Forum::default();
                    panel.error = Some("Forum unavailable · r refresh");
                }
            }
            (_, _) => {
                panel.error = Some(match &**request {
                    Request::Set(next)
                        if panel.draft().is_some_and(|tab| {
                            next.tabs.iter().any(|t| {
                                t.id == tab.id
                                    && t.app == App::Custom
                                    && t.target
                                        .as_deref()
                                        .is_some_and(vapor_proto::panel::design::installation_id)
                            })
                        }) =>
                    {
                        "Saved here · r refresh"
                    }
                    Request::Set(_) => "Edit unconfirmed · r refresh",
                    _ => "Tabs unavailable · r refresh",
                });
                // A queued continuation has no current tab after a failed
                // refresh. Drop it together with the previously displayed page.
                panel.next = None;
                panel.forum = Forum::default();
                panel.picker = None;
                panel.proposal = None;
                panel.panel = None;
                panel.title = None;
                panel.reader = reader::Reader::default();
                panel.files = files::Files::default();
                panel.clear_custom();
                panel.music = music::Music::default();
            }
        }
    }

    pub(crate) fn panel_tab(&self) -> Option<&Tab> {
        self.panel.active()
    }

    pub(crate) fn panel_focused(&self) -> bool {
        self.panel.focused && !self.panel.collapsed && self.owns_panel()
    }

    pub(super) fn temporary_reader(&self) -> bool {
        self.panel.return_to_turn.is_some() && self.owns_panel()
    }

    pub(super) fn can_show_tab_keys(&self) -> bool {
        self.can_suspend_panel() && self.panel.active().is_some() && !self.reading_full_forum()
    }

    pub fn choosing_app(&self) -> bool {
        self.panel_focused() && self.panel.picker.is_some()
    }

    /// The picker is above the tabs. Navigation here cannot switch tabs,
    /// dismiss the panel, edit a conversation, or quit the workspace.
    pub(super) fn picker_key(&mut self, key: Key) -> Option<TuiAction> {
        self.picker_input(key, false)
    }

    pub(crate) fn panel_control(&mut self, control: Control) -> Option<TuiAction> {
        if !self.owns_panel() {
            return None;
        }
        if let Control::Proposal(_, save) = &control {
            if !self.panel.collapsed && Some(&control) == self.frame.borrow().app_choice.as_ref() {
                self.panel.focused = true;
                self.proposal_input(if *save { Key::Char('a') } else { Key::Enter });
            }
            return None;
        }
        if self.panel.proposal.is_some() && !matches!(control, Control::Taller | Control::Shorter) {
            self.panel.proposal = None;
            self.frame.borrow_mut().clear();
        }
        if let Control::TitleKey(key) = control {
            self.title_key(key, crossterm::event::KeyModifiers::empty());
            return None;
        }
        if self.panel.title.is_some() {
            return None;
        }
        if let Control::FullForum(key) = control {
            if key == Key::Char('f') {
                self.open_full_forum();
            }
            return None;
        }
        if control == Control::EditLink {
            self.begin_link_edit();
            return None;
        }
        if control == Control::NoteDetails {
            self.toggle_note_details();
            return None;
        }
        if matches!(control, Control::Rename(..)) {
            self.begin_title(control);
            return None;
        }
        if let Control::ResultCitation(key, chip) = &control {
            self.follow_result_link(*key, Some(chip));
            return None;
        }
        if let Control::Citation(key, chip) = &control {
            self.follow_citation(*key, Some(chip));
            return None;
        }
        let panel = &mut self.panel;
        if control == Control::ReturnToTurn {
            if panel.return_to_turn.is_some() {
                panel.restore_turn();
                self.frame.borrow_mut().clear();
            }
            return None;
        }
        if panel.return_to_turn.is_some() {
            match control {
                Control::ReadKey(_)
                | Control::ReadRow(_)
                | Control::Taller
                | Control::Shorter
                | Control::Toggle => {}
                _ => return None,
            }
        }
        // A click from the previous frame can arrive after Space. Only
        // controls still present in the folded header may reopen the panel.
        if panel.collapsed
            && !matches!(
                control,
                Control::Toggle
                    | Control::Add
                    | Control::Taller
                    | Control::Shorter
                    | Control::Switch(_)
            )
        {
            return None;
        }
        if matches!(control, Control::Music(_))
            && !panel.music.shown(&self.frame.borrow().music_take)
        {
            return None;
        }
        panel.focused = true;
        if matches!(control, Control::Add | Control::Toggle) && panel.reader.reviewing() {
            panel.review_key(Key::Esc);
        }
        match control {
            Control::ReturnToTurn => return None,
            Control::FindKey(key) if panel.active().is_some_and(|t| t.app == App::Forum) => {
                if panel.forum.find.editing() {
                    panel.find_edit(key, crossterm::event::KeyModifiers::empty());
                } else {
                    return self.panel_key(key);
                }
            }
            Control::Result(id) => {
                if let Some(index) = panel.forum.find.row(&id) {
                    panel.open_result(index)
                }
            }
            Control::ReadKey(key)
                if panel
                    .active()
                    .is_some_and(|t| matches!(t.app, App::Notes | App::Links)) =>
            {
                panel.reading_control(key)
            }
            Control::ReadRow(index) if !panel.reader.editing() => {
                if let Some(app @ (App::Links | App::Notes)) = panel.active().map(|t| t.app) {
                    panel.open_row(app, index);
                }
            }
            Control::Add => {
                panel.collapsed = false;
                self.frame.borrow_mut().clear();
                if panel.panel.is_none() {
                    panel.refresh = None;
                } else {
                    panel.clear_custom();
                    panel.picker = Some(picker::Picker::builtins(0));
                }
            }
            Control::Toggle => {
                panel.picker = None;
                panel.collapsed = !panel.collapsed;
                panel.clear_custom();
                panel.focused = !panel.collapsed;
            }
            Control::Taller => panel.adjust(1),
            Control::Shorter => panel.adjust(-1),
            Control::Switch(id) => {
                let idx = panel.panel.as_ref()?.tabs.iter().position(|t| t.id == id)?;
                panel.collapsed = false;
                panel.show(idx);
            }
            Control::Choose(idx) => self.choose_app(idx),
            Control::Installed(id) => self.check_installation(id),
            Control::Library => return self.picker_key(Key::Char('6')),
            Control::ReloadApps => return self.picker_key(Key::Char('r')),
            Control::Thread(id) if panel.forum.rows.iter().any(|row| row.id == id) => {
                panel.load_forum(Some(id))
            }
            Control::File(id)
                if !panel.collapsed
                    && panel.active().is_some_and(|t| t.app == App::Files)
                    && panel.files.showing(&id) =>
            {
                panel.request_file(files::Request::Read {
                    id,
                    action: files::Action::Preview,
                });
            }
            Control::RetryFile
                if !panel.collapsed && panel.active().is_some_and(|tab| tab.app == App::Files) =>
            {
                panel.file_key(Key::Char('r'), false);
            }
            Control::Music(action) => panel.music_action(action),
            Control::OpenFile | Control::SaveFile
                if panel.active().is_some_and(|t| t.app == App::Files) =>
            {
                panel.file_key(
                    Key::Char(if control == Control::OpenFile {
                        'o'
                    } else {
                        's'
                    }),
                    false,
                );
            }
            Control::Custom if panel.active().is_some_and(|t| t.app == App::Custom) => {
                return self.panel_key(Key::Enter);
            }
            Control::Docs => return Some(TuiAction::OpenPanelDocs),
            _ => {}
        }
        None
    }

    pub(crate) fn panel_wheel(&mut self, key: Key) -> Option<TuiAction> {
        if self.panel.collapsed || !self.owns_panel() {
            return None;
        }
        self.panel.focused = true;
        if self.choosing_app() {
            return self.picker_input(key, true);
        }
        self.panel_input(key, true)
    }

    pub(crate) fn panel_key(&mut self, key: Key) -> Option<TuiAction> {
        self.panel_input(key, false)
    }

    fn panel_input(&mut self, key: Key, wheel: bool) -> Option<TuiAction> {
        if !self.owns_panel() {
            return None;
        }
        if self.browser_key(key) {
            return None;
        }
        if self.proposal_input(key) {
            return None;
        }
        if key == Key::Char('f') && self.panel.active().is_some_and(|tab| tab.app == App::Forum) {
            self.open_full_forum();
            return None;
        }
        if key == Key::F(2)
            && let Some(control) = self.rename_control()
        {
            self.begin_title(control);
            return None;
        }
        if self.panel.return_to_turn.is_some() && matches!(key, Key::Char('b' | 'v')) {
            return self.panel_control(Control::ReturnToTurn);
        }
        if key == Key::Char('+') {
            return self.panel_control(Control::Add);
        }
        if key == Key::Char('v') {
            self.panel.picker = None;
            self.panel.focused = !self.panel.focused;
            self.panel.collapsed = false;
            return None;
        }
        if key == Key::Char('d') && self.panel.active().is_some_and(|tab| tab.app == App::Notes) {
            self.toggle_note_details();
            return None;
        }
        let panel = &mut self.panel;
        if !panel.focused || panel.collapsed {
            return None;
        }
        if key == Key::Char('e') && panel.active().is_some_and(|tab| tab.app == App::Links) {
            self.begin_link_edit();
            return None;
        }
        if matches!(key, Key::Char('l') | Key::F(7))
            && panel.active().is_some_and(|tab| tab.app == App::Forum)
        {
            self.follow_citation(key, None);
            return None;
        }
        if let Some(Request::Forum { thread, .. }) = panel.forum_request() {
            if key == Key::Esc && thread.is_some() {
                panel.load_forum(None);
                return None;
            }
            if !matches!(key, Key::Left | Key::Right | Key::Esc) {
                return None;
            }
        }
        if !panel.collapsed
            && panel.picker.is_none()
            && panel.active().is_some_and(|t| t.app == App::Forum)
            && panel.find_key(key, wheel)
        {
            return None;
        }
        if !panel.collapsed
            && panel.picker.is_none()
            && panel
                .active()
                .is_some_and(|t| matches!(t.app, App::Notes | App::Links))
            && panel.reader_key(key, wheel)
        {
            return None;
        }
        if !panel.collapsed
            && panel.picker.is_none()
            && panel.active().is_some_and(|tab| tab.app == App::Music)
            && panel.music_key(key, &self.frame.borrow().music_take)
        {
            return None;
        }
        if panel.picker.is_none()
            && panel.active().is_some_and(|tab| tab.app == App::Files)
            && panel.file_key(key, wheel)
        {
            return None;
        }
        match key {
            Key::Esc if panel.forum.thread.is_some() => panel.load_forum(None),
            Key::Esc if panel.return_to_turn.is_some() => {
                return self.panel_control(Control::ReturnToTurn);
            }
            Key::Esc => panel.focused = false,
            Key::Left | Key::Right | Key::Char('p') if panel.return_to_turn.is_some() => {}
            Key::Char('r') => {
                panel.refresh = None;
                if panel.active().is_some_and(|t| {
                    matches!(
                        t.app,
                        App::Forum | App::Files | App::Custom | App::Notes | App::Links
                    )
                }) {
                    panel.show(panel.selected);
                }
            }
            Key::Char('=') => panel.adjust(1),
            Key::Char('-') => panel.adjust(-1),
            Key::Char(' ') => return self.panel_control(Control::Toggle),
            Key::Up | Key::Down | Key::PageDown | Key::PageUp | Key::Home | Key::End => {
                let seek = |current, last| {
                    crate::scroll::position(key, current, last, panel.visible.get())
                };
                if let Some(view) = &panel.forum.thread {
                    if let Some(Step::Fetch(start)) = view.step(key)
                        && panel.next.is_none()
                        && !matches!(panel.pending.as_deref(), Some(Request::Set(_)))
                    {
                        panel.next = Some(Request::Forum {
                            project: panel.owner.as_ref()?.project.clone(),
                            thread: Some(view.id.clone()),
                            start,
                        });
                    }
                } else if panel
                    .active()
                    .is_some_and(|t| matches!(t.app, App::Custom | App::Browser | App::Music))
                {
                    panel
                        .content_offset
                        .set(seek(panel.content_offset.get(), usize::MAX)?);
                } else {
                    let forum = &mut panel.forum;
                    forum.selected =
                        forum
                            .list
                            .navigate(key, wheel, forum.selected, forum.rows.len())?;
                }
            }
            Key::Left | Key::Right => {
                let count = panel.panel.as_ref()?.tabs.len();
                if count > 0 {
                    panel.show(if key == Key::Left {
                        (panel.selected + count - 1) % count
                    } else {
                        (panel.selected + 1) % count
                    });
                }
            }
            Key::Enter => {
                if let Some(row) = panel.forum.rows.get(panel.forum.selected) {
                    panel.load_forum(Some(row.id.clone()));
                } else if panel.active().is_some_and(|t| t.app == App::Custom)
                    && let Some(dir) = &self.apps_directory
                {
                    panel.focused = false;
                    // The displayed snapshot alone cannot reopen an installation.
                    if let Some(target) = panel.installed_target() {
                        self.apps = Some(AppsPage::from_tab(
                            dir.clone(),
                            target.to_owned(),
                            &mut self.apps_worker,
                        ));
                        self.frame.borrow_mut().clear();
                        return None;
                    }
                    return self.handle_key(Key::Char('6'));
                }
            }
            Key::Char('p') if panel.picker.is_none() && panel.active().is_some() => {
                panel.edit(|page, i| {
                    page.tabs[i].pinned = !page.tabs[i].pinned;
                    page.focus = Some(page.tabs[i].id.clone());
                })
            }
            Key::Delete if panel.picker.is_none() && panel.active().is_some() => {
                panel.edit(|page, i| {
                    page.tabs.remove(i);
                    page.focus = page
                        .tabs
                        .get(i)
                        .or_else(|| page.tabs.last())
                        .map(|t| t.id.clone());
                })
            }
            Key::Char('[' | ']') if panel.picker.is_none() && panel.active().is_some() => panel
                .edit(|page, i| {
                    let to = i
                        .saturating_add_signed(if key == Key::Char('[') { -1 } else { 1 })
                        .min(page.tabs.len() - 1);
                    page.tabs.swap(i, to);
                    page.focus = Some(page.tabs[to].id.clone());
                }),
            _ => {}
        }
        None
    }
}

impl TuiState {
    /// A pinned app remains visible and clickable while typing or moving
    /// through the conversation. Only advertise keys the panel will receive.
    fn panel_shortcuts(&self) -> bool {
        self.panel.focused && !self.replying()
    }

    fn panel_hint<'a>(&self, focused: &'a str, unfocused: &'a str) -> &'a str {
        if self.panel_shortcuts() {
            focused
        } else {
            unfocused
        }
    }

    fn panel_item(
        &self,
        frame: &mut Frame,
        mut rect: Rect,
        control: Control,
        label: &str,
        selected: bool,
    ) {
        if rect.is_empty() {
            return;
        }
        rect.height = 1;
        if (self.panel.reader.editing() || self.panel.forum.find.editing())
            && !self.reader_control_allowed(&control)
        {
            // Keep the tab name for context without promising a tab change.
            if matches!(control, Control::Switch(_)) {
                frame.render_widget(
                    Line::styled(label, Style::new().fg(color(surface::MUTED))),
                    rect,
                );
            }
            return;
        }
        let id = WidgetId::Panel(control);
        self.record(rect, id.clone());
        let mut style = Style::new().fg(color(surface::ACCENT));
        if selected {
            style = style
                .bg(color(surface::SELECTION))
                .add_modifier(Modifier::BOLD);
        }
        if self.hovered(&id) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        frame.render_widget(Paragraph::new(label).style(style), rect);
    }

    // spec[impl field.panel.above-title] spec[impl field.panel.height]
    pub(crate) fn panel_area(&self, frame: &mut Frame, area: Rect) -> Rect {
        if !self.owns_panel() || area.height < 5 || area.width < 10 {
            return area;
        }
        let panel = &self.panel;
        if let Some(title) = &panel.title {
            return self.title_area(frame, area, title);
        }
        let tabs = panel.panel.as_ref().map_or(&[][..], |p| p.tabs.as_slice());
        // spec[impl field.agent.visibility+2]
        let open = panel.picker.is_some() || tabs.iter().any(|t| t.pinned) || panel.focused;
        let desired = if !open || panel.empty() {
            1
        } else if panel.collapsed {
            2
        } else if panel.picker.is_some() {
            10
        } else {
            panel.expanded_height()
        };
        // On a short screen give an active tab the rows it needs to
        // scroll. With the session focused keep both borders, one line
        // of activity and a line each for the chapter and latest turn.
        let detail = if !panel.focused && self.workspace == WorkspaceTab::Sessions {
            crate::session_detail::SUMMARY_ROWS
        } else {
            4
        };
        let floor = if panel.focused { 6 } else { 1 };
        let height = desired
            .min(area.height.saturating_sub(detail).max(floor))
            .min(area.height);
        let viewport = Rect::new(area.x, area.y, area.width, height);
        let add = Rect::new(area.right() - 7, area.y, 7, 1);
        if panel.return_to_turn.is_some() {
            let back = if panel.reader.editing() {
                " ‹ Back"
            } else {
                " b Back"
            };
            if !self.replying()
                && self.editor == InputMode::Normal
                && (!panel.reader.editing() || self.reader_control_allowed(&Control::ReturnToTurn))
            {
                self.panel_item(frame, add, Control::ReturnToTurn, back, false);
            }
        } else {
            let add_label =
                if self.replying() || panel.reader.editing() || panel.forum.find.editing() {
                    " Apps"
                } else {
                    " + Apps"
                };
            self.panel_item(frame, add, Control::Add, add_label, panel.picker.is_some());
        }
        let mut x = area.x;
        let muted = Style::new().fg(color(surface::MUTED));
        let room = add.x - area.x;
        if let Some(text) = panel.error {
            frame.render_widget(Line::styled(text, muted), Rect::new(x, area.y, room, 1));
        } else if panel.empty() && panel.focused {
            frame.render_widget(
                Line::styled("No tabs", muted),
                Rect::new(x, area.y, room, 1),
            );
        } else if !tabs.is_empty() && open {
            // spec[impl field.tab.several]
            let width = (room / (tabs.len() as u16).min((room / 11).max(1))).clamp(1, 20);
            let slots = (room / width).max(1) as usize;
            let start = panel.selected.saturating_add(1).saturating_sub(slots);
            for (i, tab) in tabs.iter().enumerate().skip(start).take(slots) {
                let rect = Rect::new(x, area.y, width, 1);
                self.panel_item(
                    frame,
                    rect,
                    Control::Switch(tab.id.clone()),
                    &format!(" {} ", tab.title),
                    i == panel.selected && panel.picker.is_none(),
                );
                x += width;
            }
        }
        if height >= 2 {
            let y = viewport.bottom() - 1;
            let hint = if panel.collapsed {
                "⌄ Expand"
            } else {
                "⌃ Collapse"
            };
            self.panel_item(
                frame,
                Rect::new(area.x, y, 10.min(area.width), 1),
                Control::Toggle,
                hint,
                false,
            );
            if area.width >= 16 {
                self.panel_item(
                    frame,
                    Rect::new(area.x + 10, y, 3, 1),
                    Control::Shorter,
                    " − ",
                    false,
                );
                self.panel_item(
                    frame,
                    Rect::new(area.x + 13, y, 3, 1),
                    Control::Taller,
                    " + ",
                    false,
                );
            }
            let mut offset = 16;
            if area.width >= 25
                && let Some(control) = self.rename_control()
            {
                self.panel_item(
                    frame,
                    Rect::new(area.x + offset, y, 9, 1),
                    control,
                    "F2 Rename",
                    false,
                );
                offset += 10;
            }
            if area.width >= offset + 8
                && panel.return_to_turn.is_none()
                && !self.replying()
                && !panel.reader.editing()
                && !panel.forum.find.editing()
            {
                frame.render_widget(
                    Line::styled(if panel.focused { "Esc back" } else { "v Tabs" }, muted),
                    Rect::new(area.x + offset, y, area.width - offset, 1),
                );
            }
        }
        let body = Rect::new(area.x, area.y + 1, area.width, height.saturating_sub(2));
        if !body.is_empty() {
            self.frame.borrow_mut().panel = Some(viewport);
            panel
                .visible
                .set(usize::from(body.height.saturating_sub(1).max(1)));
            if let Some(picker) = &panel.picker {
                self.draw_picker(frame, body, picker);
            } else if let Some(tab) = panel.active() {
                if tab.app == App::Forum {
                    self.record(body, WidgetId::Panel(Control::ForumBody));
                    let body = self.draw_citations(frame, body);
                    let Some(body) = panel.forum.find.draw(
                        self,
                        frame,
                        body,
                        panel.forum.loaded,
                        panel.forum.thread.is_some(),
                    ) else {
                        return Rect {
                            y: area.y + height,
                            height: area.height - height,
                            ..area
                        };
                    };
                    if let Some(view) = &panel.forum.thread {
                        view.draw(
                            frame,
                            body,
                            None,
                            panel.forum_request().is_some(),
                            self.panel_shortcuts(),
                        );
                    } else if panel.forum.rows.is_empty() {
                        let text = if panel.forum.loaded {
                            "No threads here yet"
                        } else {
                            "Opening Forum…"
                        };
                        frame.render_widget(Line::styled(text, muted), body);
                    } else {
                        let rows = usize::from(body.height);
                        let start = panel.forum.list.reveal(
                            panel.forum.selected,
                            panel.forum.rows.len(),
                            rows,
                        );
                        for (y, (i, row)) in panel
                            .forum
                            .rows
                            .iter()
                            .enumerate()
                            .skip(start)
                            .take(rows)
                            .enumerate()
                        {
                            self.panel_item(
                                frame,
                                Rect::new(body.x, body.y + y as u16, body.width, 1),
                                Control::Thread(row.id.clone()),
                                &clean(&row.title, false),
                                panel.forum.selected == i,
                            );
                        }
                    }
                } else if matches!(tab.app, App::Notes | App::Links) {
                    panel.reader.draw(self, frame, body, tab.app);
                } else if tab.app == App::Music {
                    panel.draw_music(self, frame, body);
                } else if tab.app == App::Files {
                    panel.files.draw(self, frame, body);
                } else if panel.draft().is_some() {
                    self.draw_proposal(frame, body);
                } else if tab.app == App::Custom && self.apps_directory.is_some() {
                    let lines = panel.custom.as_ref().map_or_else(
                        || {
                            vec![
                                self.panel_hint(
                                    "Enter opens your app library.",
                                    "Open app library",
                                )
                                .into(),
                            ]
                        },
                        |page| {
                            page.tab_lines(
                                usize::from(body.height),
                                &panel.content_offset,
                                self.panel_shortcuts(),
                            )
                        },
                    );
                    frame.render_widget(
                        Paragraph::new(lines.into_iter().map(Line::raw).collect::<Vec<_>>()),
                        body,
                    );
                    self.record(body, WidgetId::Panel(Control::Custom));
                } else {
                    let hint = match tab.app {
                        App::Browser if self.can_expand_browser() => browser::EXPAND,
                        App::Browser => "Continue in Vapor Browser.",
                        _ => "Open this app on its host.",
                    };
                    let mut lines = vec![Line::styled(hint, muted)];
                    if let Some(target) = &tab.target {
                        lines.push(Line::raw(target.as_str()));
                    }
                    panel.draw_content(frame, body, lines);
                    if hint == browser::EXPAND && panel.content_offset.get() == 0 {
                        self.browser_trigger(frame, body);
                    }
                }
            }
        }
        Rect {
            y: area.y + height,
            height: area.height - height,
            ..area
        }
    }
}
