// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A Mission question opens a scoped conversation, never a wake or pass.
//! Keep a draft pinned to the reviewed host, Mission ID and revision.

mod edit;
use super::{SessionSource, TuiAction, TuiState, unique_session};
use crate::{compose::ComposerEdit, pointer::WidgetId, ui::shortcut_rows_with_targets};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};
use std::{cell::Cell, sync::Arc};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::{
    TaskRecord, TaskState,
    missions::{Mission, MissionStatus},
};

pub const MAX_BYTES: usize = 4096;

#[derive(serde::Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub id: String,
    pub host: String,
    pub revision: u64,
    pub prompt: String,
}

impl std::fmt::Debug for Question {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mission question").finish_non_exhaustive()
    }
}

impl Question {
    pub fn valid(&self) -> bool {
        !self.prompt.trim().is_empty()
            && self.prompt.len() <= MAX_BYTES
            && !self
                .prompt
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            && [&self.host, &self.id]
                .into_iter()
                .all(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
    }

    pub fn matches(&self, m: &Mission) -> bool {
        self.host == m.host && self.id == m.id && self.revision == m.revision
    }
}

pub enum Delivery {
    Opened(Box<TaskRecord>),
    Rejected,
    Stale,
    Unknown,
}

#[derive(Clone)]
struct Discussion {
    source: SessionSource,
    request: Arc<Question>,
}

#[derive(Default, Clone)]
pub(crate) struct Chat {
    focused: bool,
    edit: Option<Box<edit::Flow>>,
    question: Option<Question>,
    conversation: Option<Discussion>,
    pending: Option<Arc<Question>>,
    notice: Option<&'static str>,
    blocked: Option<String>,
    editor: ComposerEdit,
    width: Cell<u16>,
}

impl Chat {
    fn belongs_to(&self, m: &Mission) -> bool {
        self.question
            .as_ref()
            .is_some_and(|q| q.host == m.host && q.id == m.id)
    }

    fn keep(&self) -> bool {
        self.conversation.is_some()
            || self.blocked.is_some()
            || self.question.as_ref().is_some_and(|q| !q.prompt.is_empty())
    }

    // Dispatch may return while the wrapper is launching. Learn its IDs
    // once, then retire the link if any of them disappears or changes.
    fn observe(&mut self, tasks: &[TaskRecord], allowed: bool) {
        // A delayed dispatch may already have launched. Retire its request
        // identity on access loss and never retry the same text implicitly.
        if !allowed {
            self.edit = None;
        }
        if !allowed && let Some(request) = self.pending.take() {
            self.blocked = Some(request.prompt.clone());
        }
        let Some(Discussion { source, .. }) = self.conversation.as_mut() else {
            return;
        };
        let task = self
            .question
            .as_ref()
            .and_then(|q| unique_session(tasks, &q.host, &source.task_id));
        if allowed
            && let Some(task) = task
            && !matches!(task.state, TaskState::Exited | TaskState::Failed)
            && !task.facets.contains_key("vapor.mission")
        {
            if source.wrapper.is_none() {
                source.wrapper.clone_from(&task.session_id);
            }
            if source.account.is_none() {
                source.account.clone_from(&task.account_id);
            }
            if source.native.is_none() {
                source.native = task.facets.get(vapor_proto::NATIVE_SESSION_FACET).cloned();
            }
            if source.matches(task) {
                return;
            }
        }
        self.conversation = None;
    }
}

impl std::fmt::Debug for Chat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mission draft").finish_non_exhaustive()
    }
}

impl TuiState {
    fn chat_target(&self) -> Option<&Mission> {
        (self.editor == InputMode::Normal
            && self.workspace == WorkspaceTab::Missions
            && self.mission_detail)
            .then(|| self.missions.get(self.mission_selection))
            .flatten()
    }

    pub(super) fn chat_focused(&self) -> bool {
        self.chat.focused && self.chat_target().is_some_and(|m| self.chat.belongs_to(m))
    }

    pub(super) fn prune_chats(&mut self) {
        self.chat.observe(&self.tasks, self.allow_session_input);
        self.other_chats.retain_mut(|chat| {
            chat.observe(&self.tasks, self.allow_session_input);
            chat.keep()
        });
    }

    fn chat_for(&self, m: &Mission) -> &Chat {
        if self.chat.belongs_to(m) {
            &self.chat
        } else {
            self.other_chats
                .iter()
                .find(|chat| chat.belongs_to(m))
                .unwrap_or(&self.chat)
        }
    }

    fn chat_session(&self, m: &Mission) -> Option<&SessionSource> {
        let chat = self.chat_for(m);
        let question = chat.question.as_ref()?;
        if !self.allow_session_input
            || self.chat.pending.is_some()
            || chat.focused
            || !question.matches(m)
            || !question.prompt.is_empty()
            || chat.blocked.is_some()
        {
            return None;
        }
        let source = &chat.conversation.as_ref()?.source;
        let task = unique_session(&self.tasks, &m.host, &source.task_id)?;
        (source.matches(task)
            && task.session_id.is_some()
            && !matches!(task.state, TaskState::Exited | TaskState::Failed)
            && !task.facets.contains_key("vapor.mission"))
        .then_some(source)
    }

    // Show the person's actual question instead of the generated instructions.
    // Never recover text from a receipt if a host omits or edits its prompt.
    pub(crate) fn session_prompt<'a>(&self, task: &'a TaskRecord) -> &'a str {
        if let Some(chat) = std::iter::once(&self.chat)
            .chain(&self.other_chats)
            .filter_map(|chat| chat.conversation.as_ref())
            .find(|chat| chat.source.matches(task))
            && let Some(scope) = task.prompt.strip_suffix(&chat.request.prompt)
        {
            return &task.prompt[scope.len()..];
        }
        &task.prompt
    }

    pub(super) fn discussion_mission(&self, task: &TaskRecord) -> Option<&str> {
        let mut matches = std::iter::once(&self.chat)
            .chain(&self.other_chats)
            .filter_map(|chat| chat.conversation.as_ref())
            .filter(|discussion| discussion.source.matches(task));
        let first = &matches.next()?.request;
        (matches.next().is_none() && first.host == task.host_id.as_ref()?.0).then_some(&first.id)
    }

    // Return to a verified discussion. The ordinary reply editor owns
    // drafts and receipts. Opening it can only request input availability.
    pub(super) fn continue_chat(&mut self) -> Option<TuiAction> {
        let source = self.chat_session(self.chat_target()?)?.clone();
        if !self.open_linked_session(&source) {
            return None;
        }
        self.begin_reply()
    }

    pub(super) fn scroll_chat(&self, key: Key) {
        if let Some(flow) = &self.chat.edit {
            flow.scroll(key);
            return;
        }
        if let Some(question) = &self.chat.question {
            self.chat.editor.wheel(&question.prompt, key);
        }
    }

    pub(crate) fn begin_chat(&mut self) {
        let Some(m) = self.chat_target() else { return };
        let question = Question {
            host: m.host.clone(),
            id: m.id.clone(),
            revision: m.revision,
            prompt: String::new(),
        };
        if self.chat.pending.is_some() {
            return;
        }
        // Park the editor and its uncertain delivery together. A Mission ID
        // can occur on several hosts, and a newer revision requires review.
        if !self.chat.belongs_to(m) {
            let index = self.other_chats.iter().position(|chat| chat.belongs_to(m));
            let mut previous = std::mem::take(&mut self.chat);
            previous.focused = false;
            previous.edit = None;
            if let Some(i) = index {
                self.chat = self.other_chats.swap_remove(i);
            }
            if previous.keep() {
                self.other_chats.push(previous);
            }
        }
        if let Some(draft) = &mut self.chat.question {
            if draft.revision != question.revision {
                self.chat.edit = None;
                self.chat.conversation = None;
            }
            draft.revision = question.revision;
        } else {
            self.chat = Chat {
                question: Some(question),
                ..Default::default()
            };
        }
        self.chat.focused = true;
        self.chat.notice = None;
    }

    pub(super) fn paste_chat(&mut self, text: &str) {
        let chat = &mut self.chat;
        if chat.pending.is_none()
            && chat.edit.is_none()
            && let Some(question) = &mut chat.question
        {
            chat.notice = None;
            chat.editor.paste(&mut question.prompt, text);
        }
    }

    pub(super) fn chat_key(&mut self, key: Key, mods: Mods) -> Option<TuiAction> {
        if self.chat.edit.is_some() || key == Key::Char('e') && mods == Mods::CONTROL {
            return self.edit_key(key, mods);
        }
        if key == Key::Esc {
            self.chat.focused = false;
            return None;
        }
        let same = self
            .chat_target()
            .zip(self.chat.question.as_ref())
            .is_some_and(|(m, q)| q.matches(m));
        let chat = &mut self.chat;
        let question = chat.question.as_mut()?;
        if chat.pending.is_some() || !same {
            return None;
        }
        if chat
            .editor
            .key(&mut question.prompt, key, mods, chat.width.get().max(1))
        {
            chat.notice = None;
            return None;
        }
        if key != Key::Enter
            || !mods.is_empty()
            || !self.allow_session_input
            || chat.blocked.as_ref() == Some(&question.prompt)
        {
            return None;
        }
        if !question.valid() {
            chat.notice = Some("Use 1–4096 bytes of text");
            return None;
        }
        let request = Arc::new(question.clone());
        chat.pending = Some(Arc::clone(&request));
        Some(TuiAction::MissionChat(request))
    }

    pub fn finish_mission_chat(&mut self, request: &Arc<Question>, delivery: Delivery) {
        if !self
            .chat
            .pending
            .as_ref()
            .is_some_and(|q| Arc::ptr_eq(request, q))
        {
            return;
        }
        self.chat.pending = None;
        match delivery {
            Delivery::Opened(task) => {
                let focus =
                    self.chat.focused && self.chat_target().is_some_and(|m| request.matches(m));
                self.chat = Chat {
                    question: Some(Question {
                        host: request.host.clone(),
                        id: request.id.clone(),
                        revision: request.revision,
                        prompt: String::new(),
                    }),
                    conversation: self.allow_session_input.then(|| Discussion {
                        source: SessionSource::capture(&task),
                        request: Arc::clone(request),
                    }),
                    ..Default::default()
                };
                if focus {
                    self.leave_mission();
                    self.browser.set_query("");
                    self.activate_task(*task, false);
                    self.open_session_detail();
                }
                self.status_message = Some("Mission chat opened in Sessions.".into());
            }
            Delivery::Rejected => self.chat.notice = Some("Chat unavailable · Enter retry"),
            Delivery::Stale => self.chat.notice = Some("Mission changed · Esc then r refresh"),
            Delivery::Unknown => self.chat.blocked = Some(request.prompt.clone()),
        }
    }

    // spec[impl mission.reader.composer]
    pub(crate) fn chat_area(&self, frame: &mut Frame, area: Rect) -> Rect {
        if self.panel_blocks_detail() {
            return area;
        }
        let Some(m) = self.chat_target() else {
            return area;
        };
        let chat = self.chat_for(m);
        if area.height >= 3 && self.chat_session(m).is_some() {
            // A focused app owns c. The chat remains clickable, and i
            // always leaves the panel to start a new question.
            let controls = match (area.width >= 29, self.panel_focused()) {
                (true, true) => ["Continue chat", "i New chat"],
                (true, false) => ["c Continue chat", "i New chat"],
                (false, true) => ["Continue", "i New"],
                (false, false) => ["c Continue", "i New"],
            };
            let bottom = area.bottom() - 1;
            let row = shortcut_rows_with_targets(area.width, 1, &controls, |index, mut target| {
                target.x += area.x;
                target.y += bottom;
                let key = if index == 0 { 'c' } else { 'i' };
                self.record(target, WidgetId::MissionKey(Key::Char(key)));
            });
            frame.render_widget(
                Paragraph::new(row),
                Rect::new(area.x, bottom, area.width, 1),
            );
            return Rect::new(area.x, area.y, area.width, area.height - 1);
        }
        let question = chat
            .question
            .as_ref()
            .filter(|q| q.host == m.host && q.id == m.id);
        let focused = chat.focused && question.is_some();
        let label = if self.chat.pending.is_some() && !self.chat.belongs_to(m) {
            "Waiting for the previous Mission chat…"
        } else if chat.pending.is_some() {
            "Opening Mission chat…"
        } else if !focused && question.is_some_and(|q| !q.prompt.is_empty()) {
            "i Edit Mission question"
        } else if !focused {
            if m.status == MissionStatus::Ended {
                "i Ask · ended, read only"
            } else if area.width < 28 {
                "i Ask about this Mission"
            } else if area.width < 51 {
                "i Ask about schedule or fuel"
            } else {
                "i Ask about this Mission or change schedule or fuel"
            }
        } else if question.is_some_and(|q| !q.matches(m)) {
            "Mission changed · Esc review"
        } else if !self.allow_session_input {
            "Draft only · use local host"
        } else if question.is_some_and(|q| chat.blocked.as_ref() == Some(&q.prompt)) {
            "Check Sessions · delivery unknown"
        } else if let Some(notice) = chat.notice {
            notice
        } else if m.status == MissionStatus::Ended {
            "Enter ask · ended, read only"
        } else if area.width < 37 || !self.can_offer_mission_edit() {
            "Enter chat · Esc keep"
        } else {
            "Ctrl+E edit · Enter chat · Esc keep"
        };
        let input = question.filter(|_| focused).map(|q| {
            (
                &chat.editor,
                q.prompt.as_str(),
                &chat.width,
                chat.pending.is_none(),
            )
        });
        self.prompt_area(frame, area, WidgetId::Chat, label, input)
    }
}
