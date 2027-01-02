// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The window borrows the terminal reader's draft, availability, and
//! pending input. Moving focus never chooses a delivery time.
use super::*;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::screen) struct Message {
    pub title: String,
    pub folder: String,
    pub client: &'static str,
    pub body: String,
    pub timing: Timing,
    // Includes the task, instance, generation, revision, and working turn.
    // The host sees only the description, never a sendable target.
    target: Availability,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(in crate::screen) struct Conversation {
    pub enter: bool,
    pub back: bool,
    pub send: bool,
    pub queue: bool,
    pub steer: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Receipt>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(in crate::screen) struct Receipt {
    #[serde(skip)]
    key: InputKey,
    pub check: bool,
    pub change: Option<&'static str>,
}

/// Keep the original input key in Home. Neither a title nor a session ID
/// supplied by a host can ever withdraw a queued reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::screen) struct Resolution {
    key: InputKey,
    pub title: String,
    pub folder: String,
    pub body: String,
    pub withdraw: bool,
}

impl Screen {
    pub(in crate::screen) fn desktop_composer(&self) -> Option<(&str, &Field, bool)> {
        let reader = self
            .replies
            .reader
            .as_ref()
            .filter(|r| r.from_request.is_none())?;
        let draft = self.replies.drafts.get(&reader.id)?;
        if reader.read_only() && draft.field.is_empty() && draft.pending.is_none() {
            return None;
        }
        Some((
            &reader.id,
            &draft.field,
            !reader.read_only() && draft.pending.is_none(),
        ))
    }

    pub(in crate::screen) fn desktop_conversation(
        &self,
        selection: Option<&str>,
        editable: bool,
        reviewing: bool,
    ) -> Option<Conversation> {
        let connected = self.connected() && !self.missed;
        let current = self.desktop_composer();
        let draft = current.and_then(|(id, _, _)| self.replies.drafts.get(id));
        let message = self.desktop_message(false);
        let open = selection
            .and_then(|id| self.home.session(id))
            .is_some_and(can_receive)
            && !self.replies.open();
        let buttons = vapor_core::presentation::correspond([
            current.is_some(),
            connected,
            editable && (current.is_some() || open),
            reviewing,
            message.is_some(),
            message.is_some_and(|m| m.timing == Timing::Queue),
            self.desktop_message(true).is_some(),
        ])?;
        let status = match draft {
            Some(draft) if draft.pending.is_some() => draft.pending.as_ref()?.status().to_owned(),
            Some(draft) if !draft.note.is_empty() => draft.note.clone(),
            Some(_) if !connected => "Offline. Your draft stays here.".into(),
            Some(draft)
                if !draft.field.text().trim().is_empty()
                    && !session_input::valid_text(draft.field.text().trim()) =>
            {
                correction(draft.field.text().trim()).into()
            }
            Some(_)
                if self
                    .reading_session()
                    .and_then(|id| self.home.session(id))
                    .is_none_or(|s| !can_receive(s)) =>
            {
                "This session cannot receive replies. Copy your draft or return to the prompt."
                    .into()
            }
            Some(_)
                if self
                    .replies
                    .reader
                    .as_ref()
                    .is_some_and(|r| r.offer.is_none()) =>
            {
                "Waiting for the session.".into()
            }
            _ => String::new(),
        };
        let [enter, back, send, queue, steer] = buttons;
        Some(Conversation {
            enter,
            back,
            send,
            queue,
            steer,
            status,
            pending: self.desktop_receipt(),
        })
    }

    fn desktop_receipt(&self) -> Option<Receipt> {
        let (id, _, _) = self.desktop_composer()?;
        let pending = self.replies.drafts.get(id)?.pending.as_ref()?;
        let reader = self.replies.reader.as_ref()?;
        let check = self.connected() && !self.missed && self.can_switch() && reader.query.is_none();
        let change = if pending.can_cancel() {
            Some("withdraw")
        } else if pending.progress == Progress::Unconfirmed {
            Some("new")
        } else {
            None
        };
        Some(Receipt {
            key: pending.key.clone(),
            check,
            change,
        })
    }

    pub(in crate::screen) fn desktop_check_reply(&mut self) -> bool {
        if !self.desktop_receipt().is_some_and(|r| r.check) {
            return false;
        }
        self.check_reply(false);
        true
    }

    pub(in crate::screen) fn desktop_resolution(&self) -> Option<Resolution> {
        if !self.connected() || self.missed || !self.can_switch() {
            return None;
        }
        let receipt = self.desktop_receipt()?;
        let change = receipt.change?;
        let (id, field, _) = self.desktop_composer()?;
        let session = self.home.session(id);
        Some(Resolution {
            key: receipt.key,
            title: session.map_or_else(|| "Session unavailable".into(), |s| s.title.clone()),
            folder: session.map_or_else(String::new, |s| s.folder.clone()),
            body: field.text().to_owned(),
            withdraw: change == "withdraw",
        })
    }

    pub(in crate::screen) fn desktop_resolve(&mut self, review: &Resolution) -> bool {
        if self.desktop_resolution().as_ref() != Some(review)
            || !self.desktop_receipt().is_some_and(|r| r.check)
        {
            return false;
        }
        if review.withdraw {
            self.check_reply(true);
            true
        } else {
            self.start_new_reply()
        }
    }

    pub(in crate::screen) fn desktop_message(&self, steer: bool) -> Option<Message> {
        let (id, field, editable) = self.desktop_composer()?;
        let session = self.home.session(id).filter(|s| can_receive(s))?;
        let reader = self.replies.reader.as_ref()?;
        let body = field.text().trim();
        if !editable
            || body.is_empty()
            || !session_input::valid_text(body)
            || self.away.is_some()
            || self.missed
            || self.archiving()
            || !self.held.is_empty()
            || self.replies.voice.is_open()
            || self.paste_notice.is_some()
        {
            return None;
        }
        let timing = if steer {
            reader.steer(session).then_some(Timing::Steer)?
        } else {
            reader.timing(session)?
        };
        Some(Message {
            title: session.title.clone(),
            folder: session.folder.clone(),
            client: session.client.name(),
            body: body.to_owned(),
            target: reader.offer.as_deref()?.clone(),
            timing,
        })
    }

    pub(in crate::screen) fn desktop_send(&mut self, message: &Message, displayed: u64) -> bool {
        let steer = message.timing == Timing::Steer;
        if self.desktop_message(steer).as_ref() != Some(message) {
            return false;
        }
        // Once the entire current review has stayed visible, give the
        // original control the time of that first exposure, then use
        // the same guard, input key, and reconciliation as the terminal.
        self.replies.shown(displayed);
        self.submit_reply(steer, self.ms);
        self.replies
            .drafts
            .get(&message.target.target.subject.task_id)
            .is_some_and(|d| {
                d.pending
                    .as_ref()
                    .is_some_and(|p| p.timing == message.timing)
            })
    }

    pub(in crate::screen) fn desktop_return_to_prompt(&mut self) {
        // Terminal focus changes clear the active highlight. Each native
        // document keeps its own selection until the person changes it.
        let selection = self.desktop_composer().and_then(|(id, field, editable)| {
            editable.then(|| (id.to_owned(), field.anchor(), field.at()))
        });
        self.leave_detail();
        if let Some((id, anchor, caret)) = selection
            && let Some(draft) = self.replies.drafts.get_mut(&id)
        {
            draft.field.desktop_select(anchor, caret);
        }
        self.move_to(Which::Prompt);
    }
}
