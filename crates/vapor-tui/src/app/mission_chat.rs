// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A Mission question opens a scoped conversation, never a wake or pass.
//! Keep a draft pinned to the reviewed host, Mission ID and revision.

use super::{TuiAction, TuiState};
use crate::{compose::ComposerEdit, pointer::WidgetId};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use ratatui::{Frame, layout::Rect};
use std::{cell::Cell, sync::Arc};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::{
    TaskRecord,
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

#[derive(Default, Clone)]
pub(crate) struct Chat {
    focused: bool,
    question: Option<Question>,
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

    pub(super) fn scroll_chat(&self, key: Key) {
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
            if let Some(i) = index {
                self.chat = self.other_chats.swap_remove(i);
            }
            if previous.blocked.is_some()
                || previous
                    .question
                    .as_ref()
                    .is_some_and(|q| !q.prompt.is_empty())
            {
                self.other_chats.push(previous);
            }
        }
        if let Some(draft) = &mut self.chat.question {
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
            && let Some(question) = &mut chat.question
        {
            chat.notice = None;
            chat.editor.paste(&mut question.prompt, text);
        }
    }

    pub(super) fn chat_key(&mut self, key: Key, mods: Mods) -> Option<TuiAction> {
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
                self.chat = Chat::default();
                if focus {
                    self.workspace = WorkspaceTab::Sessions;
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
        let Some(m) = self.chat_target() else {
            return area;
        };
        let chat = if self.chat.belongs_to(m) {
            &self.chat
        } else {
            self.other_chats
                .iter()
                .find(|draft| draft.belongs_to(m))
                .unwrap_or(&self.chat)
        };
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
            if area.width < 49 {
                "i Ask about this Mission"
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
        } else {
            "Enter open Mission chat · Esc keep"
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
