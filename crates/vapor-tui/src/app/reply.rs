// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person's next turn stays bound to one session. Never dispatch a new task
//! as a fallback, even if a host refresh replaces the selected conversation.

use super::{SessionSource, TuiAction, TuiState};
use crate::{compose::ComposerEdit, pointer::WidgetId, ui::color};
use crossterm::event::{KeyCode as Key, KeyModifiers as Mods};
use ratatui::{Frame, layout::Rect, style::Style, text::Line, widgets::Paragraph};
use std::{cell::Cell, sync::Arc};
use vapor_app_core::{InputMode, WorkspaceTab};
use vapor_proto::{
    selection_effects::request_id, session_approval::Subject, session_input::*, surface,
};

#[derive(PartialEq, Eq)]
pub enum InputRequest {
    Read(Subject),
    Send(SendInput),
    Status(InputKey),
    Cancel(InputKey),
}

impl std::fmt::Debug for InputRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session input")
    }
}

pub enum InputResponse {
    Offer(Availability),
    Receipt(Receipt),
}

#[derive(Clone, Default)]
pub(crate) struct Reply {
    source: Option<SessionSource>,
    offer: Option<Availability>,
    pending: Option<Arc<InputRequest>>,
    submitted: Option<(InputKey, Phase)>,
    steering: bool,
    focused: bool,
    editor: ComposerEdit,
    width: Cell<u16>,
    draft: String,
    notice: Option<&'static str>,
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session reply").finish_non_exhaustive()
    }
}

impl Reply {
    fn start(&mut self, operation: InputRequest) -> Option<TuiAction> {
        let operation = Arc::new(operation);
        self.pending = Some(Arc::clone(&operation));
        self.notice = None;
        Some(TuiAction::SessionInput(operation))
    }

    fn hint(&self) -> &'static str {
        if !self.focused {
            return if self.submitted.is_some() {
                "i Check delivery"
            } else if self.draft.is_empty() {
                "i Reply to session"
            } else {
                "i Edit reply"
            };
        }
        if self.pending.is_some() {
            return "Waiting for host…";
        }
        if let Some((_, phase)) = &self.submitted {
            return if *phase == Phase::Queued {
                "Queued · Ctrl+X cancel"
            } else {
                "Unknown · Enter check status"
            };
        }
        if let Some(note) = self.notice {
            return note;
        }
        match self.offer.as_ref() {
            Some(a) if a.idle => "Enter reply · Esc keep",
            Some(a) if a.steer_turn.is_some() => "F7 steer · Enter queue",
            Some(_) => "Enter queue · F7 check",
            None => "Unavailable · Enter retry",
        }
    }

    fn writable(&self) -> bool {
        self.focused && self.submitted.is_none()
    }

    fn leave(&mut self) {
        self.focused = false;
        self.offer = None;
        self.notice = None;
        if matches!(self.pending.as_deref(), Some(InputRequest::Read(_))) {
            self.pending = None;
        }
    }

    fn pending_request(&self, request: &Arc<InputRequest>) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, request))
    }

    fn bound_to(&self, task: &vapor_proto::TaskRecord) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.matches(task))
    }

    fn live(&self, tasks: &[vapor_proto::TaskRecord]) -> bool {
        let Some(source) = &self.source else {
            return false;
        };
        source
            .host
            .as_ref()
            .and_then(|host| super::unique_session(tasks, &host.0, &source.task_id))
            .is_some_and(|task| {
                source.matches(task)
                    && !matches!(
                        task.state,
                        vapor_proto::TaskState::Failed | vapor_proto::TaskState::Exited
                    )
            })
    }
}

impl TuiState {
    pub fn enable_session_input(&mut self, allowed: bool) {
        self.allow_session_input = allowed;
        if !allowed {
            self.prune_chats();
            self.reply = Reply::default();
            self.other_replies.clear();
        }
    }

    fn reply_target(&self) -> Option<Subject> {
        let task = self.selected_task()?;
        if !self.allow_session_input
            || self.workspace != WorkspaceTab::Sessions
            || self.editor != InputMode::Normal
            || matches!(
                task.state,
                vapor_proto::TaskState::Failed | vapor_proto::TaskState::Exited
            )
            || !(self.detail_open || self.sessions.viewport == vapor_proto::ViewportClass::Regular)
        {
            return None;
        }
        let subject = Subject {
            host_id: task.host_id.as_ref()?.0.clone(),
            task_id: task.id.clone(),
            session_id: task.session_id.as_ref()?.0.clone(),
            created_at_secs: task.created_at_secs,
        };
        super::unique_session(&self.tasks, &subject.host_id, &subject.task_id)?;
        subject.valid().then_some(subject)
    }

    // Only a host refresh can invalidate another session. Do not scan
    // every parked draft for each keystroke, or lose it to a search.
    pub(super) fn prune_replies(&mut self) {
        self.other_replies.retain(|reply| reply.live(&self.tasks));
        if self.reply.source.is_some() && !self.reply.live(&self.tasks) {
            self.reply = Reply::default();
        }
    }

    // spec[impl ui.focus.prompt]
    pub(super) fn recheck_reply(&mut self) {
        if self.reply.source.is_none() && self.other_replies.is_empty() {
            return;
        }
        let selected = self.selected_task();
        if !selected.is_some_and(|task| self.reply.bound_to(task)) {
            let index = selected.and_then(|task| {
                self.other_replies
                    .iter()
                    .position(|reply| reply.bound_to(task))
            });
            let mut previous = std::mem::take(&mut self.reply);
            previous.leave();
            if let Some(i) = index {
                self.reply = self.other_replies.swap_remove(i);
            }
            if !previous.draft.is_empty() || previous.submitted.is_some() {
                self.other_replies.push(previous);
            }
        } else if self.reply_target().is_none() {
            self.reply.leave();
        }
    }

    pub(crate) fn replying(&self) -> bool {
        self.reply.focused || self.chat_focused()
    }

    pub(super) fn can_reply(&self) -> bool {
        self.reply_target().is_some()
    }

    pub(crate) fn has_reply_tab(&self) -> bool {
        self.sessions.viewport == vapor_proto::ViewportClass::Regular && self.can_reply()
    }

    pub(crate) fn scroll_reply(&self, key: Key) {
        if self.chat_focused() {
            self.scroll_chat(key);
        } else {
            self.reply.editor.wheel(&self.reply.draft, key);
        }
    }

    pub(crate) fn begin_reply(&mut self) -> Option<TuiAction> {
        let subject = self.reply_target()?;
        if self.reply.focused {
            return None;
        }
        let source = SessionSource::capture(self.selected_task()?);
        let reply = &mut self.reply;
        if reply.source.as_ref() != Some(&source) {
            *reply = Reply {
                source: Some(source),
                ..Default::default()
            };
        }
        reply.focused = true;
        self.open_session_detail();
        if self.reply.pending.is_none() && self.reply.submitted.is_none() {
            return self.reply.start(InputRequest::Read(subject));
        }
        None
    }

    pub fn paste_reply(&mut self, text: &str) {
        if self.chat_focused() {
            return self.paste_chat(text);
        }
        if self.reply.writable() && self.reply_target().is_some() {
            self.reply.notice = None;
            self.reply.editor.paste(&mut self.reply.draft, text);
        }
    }

    pub(super) fn reply_key(&mut self, key: Key, mods: Mods) -> Option<TuiAction> {
        if self.chat_focused() {
            return self.chat_key(key, mods);
        }
        self.recheck_reply();
        let subject = self.reply_target()?;
        let reply = &mut self.reply;
        if !reply.focused {
            return None;
        }
        if key == Key::Esc
            || matches!(key, Key::Tab | Key::BackTab) && (mods - Mods::SHIFT).is_empty()
        {
            reply.leave();
            return None;
        }
        if let Some((receipt, phase)) = &reply.submitted {
            if reply.pending.is_some() {
                return None;
            }
            return match (key, mods) {
                (Key::Enter, Mods::NONE) => reply.start(InputRequest::Status(receipt.clone())),
                (Key::Char('x'), Mods::CONTROL) if *phase == Phase::Queued => {
                    reply.start(InputRequest::Cancel(receipt.clone()))
                }
                _ => None,
            };
        }
        if reply
            .editor
            .key(&mut reply.draft, key, mods, reply.width.get().max(1))
        {
            reply.notice = None;
            return None;
        }
        // spec[impl session.live.steer]
        let steering = key == Key::F(7);
        if (!steering && key != Key::Enter) || !mods.is_empty() || reply.pending.is_some() {
            return None;
        }
        let Some(offer) = &reply.offer else {
            return reply.start(InputRequest::Read(subject));
        };
        if steering && offer.steer_turn.is_none() {
            // A check can reveal a later turn. Only another explicit press
            // can send the preserved draft to the newly displayed turn.
            reply.offer = None;
            return reply.start(InputRequest::Read(subject));
        }
        if offer.target.subject != subject {
            return None;
        }
        if !valid_text(&reply.draft) {
            reply.notice = Some("One line · 1–500 plain bytes");
            return None;
        }
        let mut random = [0u8; 16];
        if ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut random).is_err() {
            reply.notice = Some("Cannot prepare request");
            return None;
        }
        let key = InputKey {
            request_id: format!("{:032x}", u128::from_be_bytes(random)),
            subject,
        };
        reply.submitted = Some((key.clone(), Phase::OutcomeUnknown));
        reply.steering = steering;
        reply.start(InputRequest::Send(SendInput {
            request_id: key.request_id,
            prompt_revision: offer.prompt_revision,
            steer_turn: if steering {
                offer.steer_turn.clone()
            } else {
                None
            },
            timing: if steering {
                Timing::Steer
            } else if offer.idle {
                Timing::Reply
            } else {
                Timing::Queue
            },
            target: offer.target.clone(),
            text: reply.draft.clone(),
        }))
    }

    /// Never retry an unconfirmed submission. Even after a transport error,
    /// Enter checks the request ID of that submission until it is settled.
    pub fn finish_session_input(
        &mut self,
        request: &Arc<InputRequest>,
        result: Option<InputResponse>,
    ) {
        self.recheck_reply();
        // A send can settle after focus moved. Resolve that request only,
        // without disturbing the newly selected editor or its status.
        let current = self.reply.pending_request(request);
        let reply = if current {
            &mut self.reply
        } else if let Some(reply) = self
            .other_replies
            .iter_mut()
            .find(|r| r.pending_request(request))
        {
            reply
        } else {
            return;
        };
        reply.pending = None;
        match (&**request, result) {
            (InputRequest::Read(asked), Some(InputResponse::Offer(offer)))
                if *asked == offer.target.subject
                    && request_id(&offer.target.generation)
                    && request_id(&offer.target.instance)
                    && offer
                        .steer_turn
                        .as_deref()
                        .is_none_or(|id| !offer.idle && request_id(id))
                    && reply.focused =>
            {
                reply.offer = Some(offer)
            }
            (_, Some(InputResponse::Receipt(receipt)))
                if reply
                    .submitted
                    .as_ref()
                    .is_some_and(|(k, _)| k.request_id == receipt.request_id) =>
            {
                if reply.steering && !matches!(receipt.phase, Phase::Submitted | Phase::Refused) {
                    return;
                }
                match receipt.phase {
                    Phase::Submitted => {
                        let source = reply.source.take();
                        *reply = Reply::default();
                        if current {
                            self.status_message = Some("Reply submitted.".into());
                            if let Some(source) = source {
                                self.refresh_links_after_reply(&source);
                            }
                        }
                    }
                    Phase::Queued | Phase::OutcomeUnknown => {
                        if let Some((_, phase)) = &mut reply.submitted {
                            *phase = receipt.phase;
                        }
                    }
                    Phase::Refused | Phase::Cancelled | Phase::Expired => {
                        reply.submitted = None;
                        reply.offer = None;
                        reply.notice = Some("Not sent · Enter reconnect");
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn reply_area(&self, frame: &mut Frame, area: Rect) -> Rect {
        if self.reply_target().is_none() || area.height < 3 {
            return area;
        }
        let reply = &self.reply;
        let input = reply.focused.then_some((
            &reply.editor,
            reply.draft.as_str(),
            &reply.width,
            reply.writable(),
        ));
        self.prompt_area(frame, area, WidgetId::Reply, reply.hint(), input)
    }

    pub(super) fn prompt_area(
        &self,
        frame: &mut Frame,
        area: Rect,
        target: WidgetId,
        label: &str,
        input: Option<(&ComposerEdit, &str, &Cell<u16>, bool)>,
    ) -> Rect {
        if area.height < 3 || area.width == 0 {
            return area;
        }
        let height = if input.is_some() {
            // Leave room for one pinned tab row and the conversation even
            // when a short terminal needs a one-line scrolling editor.
            let reserve = if target == WidgetId::Reply {
                crate::session_detail::SUMMARY_ROWS + 1
            } else {
                2
            };
            area.height.saturating_sub(reserve).clamp(2, 4)
        } else {
            1
        };
        let hint = Rect::new(area.x, area.bottom() - height, area.width, 1);
        let style = Style::new().fg(color(surface::ACCENT));
        frame.render_widget(Line::styled(label, style), hint);
        self.record(hint, target.clone());
        if let Some((editor, draft, width, writable)) = input {
            let body = Rect::new(hint.x, hint.bottom(), hint.width, height - 1);
            width.set(body.width);
            let view = editor.view(draft, body.width, body.height);
            frame.render_widget(
                Paragraph::new(view.lines.into_iter().map(Line::raw).collect::<Vec<_>>())
                    .style(Style::new().bg(color(surface::SELECTION))),
                body,
            );
            if writable && view.caret.0 < body.width && view.caret.1 < body.height {
                frame.set_cursor_position((body.x + view.caret.0, body.y + view.caret.1));
            }
            self.record(body, target);
        }
        Rect {
            height: area.height - height,
            ..area
        }
    }
}
