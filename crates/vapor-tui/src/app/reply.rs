// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person's next turn stays bound to one session. Never dispatch a new task
//! as a fallback, even if a host refresh replaces the selected conversation.

#[cfg(test)]
mod links;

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

// The host holds up to eight turns. Retain the editor and receipt for each
// one only on this device, in the session where the person wrote it.
const MAX_FOLLOW_UPS: usize = 8;

#[derive(Clone, Default)]
struct FollowUp {
    editor: ComposerEdit,
    draft: String,
    submitted: Option<(InputKey, Phase)>,
    steering: bool,
    notice: Option<&'static str>,
}

#[derive(Clone, Default)]
pub(crate) struct Reply {
    before: Vec<FollowUp>,
    after: Vec<FollowUp>,
    source: Option<SessionSource>,
    offer: Option<Availability>,
    pending: Option<Arc<InputRequest>>,
    active: FollowUp,
    // Buffered keys must not cancel a new selection or steer a turn
    // discovered by the preceding key until the change is visible.
    painted: Cell<bool>,
    checked_steering: bool,
    focused: bool,
    width: Cell<u16>,
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session reply").finish_non_exhaustive()
    }
}

impl Reply {
    fn start(&mut self, operation: InputRequest) -> Option<TuiAction> {
        let operation = Arc::new(operation);
        self.painted.set(false);
        self.checked_steering = false;
        self.pending = Some(Arc::clone(&operation));
        self.active.notice = None;
        Some(TuiAction::SessionInput(operation))
    }

    fn has_others(&self) -> bool {
        !self.before.is_empty() || !self.after.is_empty()
    }

    fn select(&mut self, other: FollowUp) -> FollowUp {
        // Each composition requires a fresh read. Moving between receipts
        // never reuses an earlier reply or correction opportunity.
        self.offer = None;
        self.painted.set(false);
        std::mem::replace(&mut self.active, other)
    }

    fn can_add(&self) -> bool {
        self.after.is_empty()
            && self.before.len() + 1 < MAX_FOLLOW_UPS
            && matches!(self.active.submitted, Some((_, Phase::Queued)))
    }

    // spec[impl session.live.queue]
    fn navigate(&mut self, key: Key, subject: Subject) -> Option<TuiAction> {
        if self.pending.is_some() {
            return None;
        }
        let back = key == Key::Up || key == Key::F(6) && !self.before.is_empty();
        let next = if back {
            self.before.pop()?
        } else if key == Key::F(6) && !self.after.is_empty() {
            // At the first receipt, F6 wraps to the most recent draft.
            self.after.remove(0)
        } else if let Some(later) = self.after.pop() {
            later
        } else if key == Key::Down && self.can_add() {
            FollowUp::default()
        } else {
            return None;
        };
        let previous = self.select(next);
        if back {
            self.after.push(previous);
        } else {
            self.before.push(previous);
            if key == Key::F(6) {
                self.before.extend(self.after.drain(..).rev());
            }
        }
        if self.active.submitted.is_none() {
            return self.start(InputRequest::Read(subject));
        }
        None
    }

    fn hint(&self) -> &'static str {
        if !self.focused {
            return if self.active.submitted.is_some() || self.has_others() {
                "i Check delivery"
            } else if self.active.draft.is_empty() {
                "i Reply to session"
            } else {
                "i Edit reply"
            };
        }
        if self.pending.is_some() {
            return "Waiting for host…";
        }
        if let Some((_, phase)) = &self.active.submitted {
            return if *phase == Phase::Queued {
                "Queued · ↓ add · Ctrl+X cancel"
            } else {
                "Unknown · Enter check status"
            };
        }
        if let Some(note) = self.active.notice {
            return note;
        }
        match self.offer.as_ref() {
            Some(a) if a.idle => "Enter reply · Esc keep",
            Some(a) if a.steer_turn.is_some() => "F7 steer · Enter queue",
            Some(_) if self.checked_steering => "Can't steer · Enter queue",
            Some(_) => "Enter queue · F7 check",
            None => "Unavailable · Enter retry",
        }
    }

    fn writable(&self) -> bool {
        self.focused && self.active.submitted.is_none()
    }

    fn leave(&mut self) {
        self.focused = false;
        self.painted.set(false);
        self.offer = None;
        self.active.notice = None;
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
            self.kept_host(None);
            self.prune_chats();
            self.reply = Reply::default();
            self.other_replies.clear();
        }
    }

    fn reply_target(&self) -> Option<Subject> {
        if !self.detail_open && self.sessions.viewport != vapor_proto::ViewportClass::Regular {
            return None;
        }
        self.selected_subject()
    }

    pub(super) fn selected_subject(&self) -> Option<Subject> {
        let task = self.selected_task()?;
        if !self.allow_session_input
            || self.workspace != WorkspaceTab::Sessions
            || self.editor != InputMode::Normal
            || matches!(
                task.state,
                vapor_proto::TaskState::Failed | vapor_proto::TaskState::Exited
            )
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
            if !previous.active.draft.is_empty()
                || previous.active.submitted.is_some()
                || previous.has_others()
            {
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

    pub(crate) fn delivery_actions(&self) -> Option<&'static [&'static str]> {
        let reply = &self.reply;
        if !reply.focused || reply.pending.is_some() {
            return None;
        }
        if reply.active.submitted.is_some() {
            return Some(if reply.has_others() {
                &["Enter check", "↑↓ move", "Esc back"]
            } else {
                &["Enter check", "Esc back"]
            });
        }
        if reply.checked_steering
            && reply
                .offer
                .as_ref()
                .is_some_and(|o| !o.idle && o.steer_turn.is_none())
        {
            return Some(if reply.has_others() {
                &["F7 recheck", "F6 switch", "Esc keep draft"]
            } else {
                &["F7 recheck", "Esc keep draft"]
            });
        }
        reply
            .has_others()
            .then_some(&["F6 switch", "Esc keep draft", "Tab grid", "Ctrl+Z undo"])
    }

    pub(crate) fn has_reply_tab(&self) -> bool {
        self.sessions.viewport == vapor_proto::ViewportClass::Regular && self.can_reply()
    }

    pub(crate) fn scroll_reply(&self, key: Key) {
        if self.chat_focused() {
            self.scroll_chat(key);
        } else {
            self.reply
                .active
                .editor
                .wheel(&self.reply.active.draft, key);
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
        if self.reply.pending.is_none() && self.reply.active.submitted.is_none() {
            return self.reply.start(InputRequest::Read(subject));
        }
        None
    }

    pub fn paste_reply(&mut self, text: &str) {
        if self.chat_focused() {
            return self.paste_chat(text);
        }
        if self.reply.writable() && self.reply_target().is_some() {
            self.reply.active.notice = None;
            self.reply
                .active
                .editor
                .paste(&mut self.reply.active.draft, text);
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
        if mods.is_empty()
            && (key == Key::F(6)
                || reply.active.submitted.is_some() && matches!(key, Key::Up | Key::Down))
        {
            return reply.navigate(key, subject);
        }
        if let Some((receipt, phase)) = &reply.active.submitted {
            if reply.pending.is_some() {
                return None;
            }
            return match (key, mods) {
                (Key::Enter, Mods::NONE) => reply.start(InputRequest::Status(receipt.clone())),
                (Key::Char('x'), Mods::CONTROL)
                    if *phase == Phase::Queued && reply.painted.get() =>
                {
                    reply.start(InputRequest::Cancel(receipt.clone()))
                }
                _ => None,
            };
        }
        if reply
            .active
            .editor
            .key(&mut reply.active.draft, key, mods, reply.width.get().max(1))
        {
            reply.active.notice = None;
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
            let action = reply.start(InputRequest::Read(subject));
            reply.checked_steering = true;
            return action;
        }
        if offer.target.subject != subject || (steering && !reply.painted.get()) {
            return None;
        }
        if !valid_text(&reply.active.draft) {
            reply.active.notice = Some("One line · 1–500 plain bytes");
            return None;
        }
        let mut random = [0u8; 16];
        if ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut random).is_err() {
            reply.active.notice = Some("Cannot prepare request");
            return None;
        }
        let key = InputKey {
            request_id: format!("{:032x}", u128::from_be_bytes(random)),
            subject,
        };
        reply.active.submitted = Some((key.clone(), Phase::OutcomeUnknown));
        reply.active.steering = steering;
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
            text: reply.active.draft.clone(),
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
        // A lost cancel or status response cannot establish that an entry
        // still waits. Check the original ID before allowing a new action.
        if matches!(
            &**request,
            InputRequest::Cancel(_) | InputRequest::Status(_)
        ) && let Some((_, phase)) = &mut reply.active.submitted
        {
            *phase = Phase::OutcomeUnknown;
        }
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
                    .active
                    .submitted
                    .as_ref()
                    .is_some_and(|(k, _)| k.request_id == receipt.request_id) =>
            {
                if reply.active.steering
                    && !matches!(receipt.phase, Phase::Submitted | Phase::Refused)
                {
                    return;
                }
                match receipt.phase {
                    Phase::Submitted => {
                        let source = reply.source.clone();
                        if let Some(next) = reply.after.pop().or_else(|| reply.before.pop()) {
                            reply.select(next);
                        } else {
                            *reply = Reply::default();
                        }
                        if current {
                            self.status_message = Some("Reply submitted.".into());
                            if let Some(source) = source {
                                self.refresh_links_after_reply(&source);
                            }
                        }
                    }
                    Phase::Queued | Phase::OutcomeUnknown => {
                        if let Some((_, phase)) = &mut reply.active.submitted {
                            *phase = receipt.phase;
                        }
                    }
                    Phase::Refused | Phase::Cancelled | Phase::Expired => {
                        reply.active.submitted = None;
                        reply.offer = None;
                        reply.active.notice = Some(match receipt.phase {
                            Phase::Cancelled => "Cancelled · Enter reconnect",
                            Phase::Expired => "Expired · Enter reconnect",
                            _ => "Not sent · Enter reconnect",
                        });
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn reply_area(&self, frame: &mut Frame, area: Rect) -> Rect {
        self.reply.painted.set(false);
        if self.panel_blocks_detail()
            || self.reply_target().is_none()
            || area.height < 3
            || area.width == 0
        {
            return area;
        }
        let reply = &self.reply;
        let input = reply.focused.then_some((
            &reply.active.editor,
            reply.active.draft.as_str(),
            &reply.width,
            reply.writable(),
        ));
        let position;
        let label = if reply.focused
            && reply.pending.is_none()
            && reply.has_others()
            && matches!(reply.active.submitted, Some((_, Phase::Queued)))
        {
            let current = reply.before.len() + 1;
            let count = current + reply.after.len();
            let next = if reply.can_add() { "↓ add" } else { "·" };
            position = format!("Queued {current}/{count} {next} Ctrl+X cancel");
            &position
        } else {
            reply.hint()
        };
        reply.painted.set(reply.focused && reply.pending.is_none());
        self.prompt_area(frame, area, WidgetId::Reply, label, input)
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
