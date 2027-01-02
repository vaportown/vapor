// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One in-memory notice for the numbered request that Home just made.
//! This observes the usual reply path. It cannot enqueue or retry a write.
use super::{Row, Screen, Which};
use serde::Serialize;
use vapor_core::presentation::{Delivery, DeliveryEvent};
use vapor_proto::home::{HomeReply, HomeRequest, Refusal};

pub(in crate::screen) struct Ticket {
    number: u64,
    // Only an existing list row can disclose this session ID to a host.
    start: Option<String>,
    phase: Delivery,
    setting: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Notice {
    pub title: &'static str,
    pub detail: &'static str,
    pub waiting: bool,
    pub problem: bool,
    pub session: Option<String>,
}

impl Ticket {
    pub(super) fn new(number: u64, request: &HomeRequest) -> Option<Self> {
        let start = match request {
            HomeRequest::Start { key, .. } => Some(key.clone()),
            HomeRequest::Answer { .. } | HomeRequest::Set { confirm: false, .. } => None,
            _ => return None,
        };
        Some(Self {
            number,
            setting: matches!(request, HomeRequest::Set { .. }),
            phase: Delivery::Idle.after(start.is_some(), DeliveryEvent::Sent),
            start,
        })
    }

    pub(in crate::screen) fn interrupt(&mut self) {
        self.phase = self
            .phase
            .after(self.start.is_some(), DeliveryEvent::Disconnect);
    }

    pub(in crate::screen) fn observe(&mut self, number: u64, reply: &mut HomeReply) {
        if number != self.number || !self.waiting() {
            return;
        }
        let event = match &*reply {
            HomeReply::Done => DeliveryEvent::Done,
            // Native subscription starts use Home's 32-digit hex key
            // directly as the session ID. A different row is no receipt.
            HomeReply::Started { id } if !id.is_empty() && self.start.as_ref() == Some(id) => {
                DeliveryEvent::Started
            }
            HomeReply::Refused {
                why: Refusal::Gone | Refusal::Changed,
                ..
            } => DeliveryEvent::Changed,
            // The link also reports Failed when it loses a reply. A removed
            // question or a new session row alone is no proof of delivery.
            HomeReply::Refused {
                why: Refusal::Failed,
                ..
            } => DeliveryEvent::Unknown,
            HomeReply::Refused { .. } => DeliveryEvent::Declined,
            _ => DeliveryEvent::Unknown,
        };
        self.phase = self.phase.after(self.start.is_some(), event);
        if self.phase == Delivery::Uncertain && !matches!(reply, HomeReply::Refused { .. }) {
            // Keep the underlying editor in agreement. In particular,
            // a reply of the wrong type cannot replace an existing draft.
            *reply = HomeReply::Refused {
                why: Refusal::Failed,
                say: "Delivery unconfirmed.".into(),
            };
        }
    }

    fn waiting(&self) -> bool {
        matches!(self.phase, Delivery::Waiting | Delivery::Interrupted)
    }

    pub(super) fn dismissible(&self) -> bool {
        self.phase
            .after(self.start.is_some(), DeliveryEvent::Dismiss)
            == Delivery::Idle
    }

    pub(super) fn notice(&self, rows: &[Row]) -> Notice {
        let launch = self.start.is_some();
        let (title, detail) = match (launch, self.phase) {
            (true, Delivery::Waiting) => (
                "Starting session…",
                "Waiting for Home to confirm the start.",
            ),
            (false, Delivery::Waiting) if self.setting => (
                "Saving setting…",
                "Waiting for Home to confirm your change.",
            ),
            (false, Delivery::Waiting) => (
                "Sending answer…",
                "Waiting for Home to confirm your answer.",
            ),
            (_, Delivery::Interrupted) => (
                "Waiting for confirmation",
                "The connection dropped. Check the result before trying again.",
            ),
            (true, Delivery::Confirmed) => (
                "Session started",
                "You can open the session or keep working here.",
            ),
            (false, Delivery::Confirmed) if self.setting => (
                "Setting saved",
                "The new value will appear when Settings refreshes.",
            ),
            (false, Delivery::Confirmed) => (
                "Answer accepted",
                "Your new-session prompt is still separate.",
            ),
            (true, Delivery::Changed) => (
                "Start options changed",
                "Check the model and login before reviewing the prompt again.",
            ),
            (false, Delivery::Changed | Delivery::Declined) if self.setting => (
                "Setting unchanged",
                "Check the current setting or open Terminal for details.",
            ),
            (false, Delivery::Changed) => (
                "Question changed or closed",
                "Check Needs you for the current question.",
            ),
            (true, Delivery::Declined) => (
                "Start declined",
                "Review your prompt and login. Terminal has more details.",
            ),
            (false, Delivery::Declined) => (
                "Answer declined",
                "Check Needs you or open Terminal for details.",
            ),
            (true, _) => (
                "Start unconfirmed",
                "Check Sessions before trying again. Vapor will not resend the prompt automatically.",
            ),
            (false, _) if self.setting => (
                "Save unconfirmed",
                "Check Settings before trying again. Vapor will not repeat this change.",
            ),
            (false, _) => (
                "Answer unconfirmed",
                "Check Needs you before trying again. Vapor will not resend the answer automatically.",
            ),
        };
        let session = self
            .start
            .as_ref()
            .filter(|id| {
                launch && self.phase == Delivery::Confirmed && rows.iter().any(|r| &r.id == *id)
            })
            .cloned();
        Notice {
            title,
            detail,
            waiting: self.waiting(),
            session,
            problem: !matches!(self.phase, Delivery::Waiting | Delivery::Confirmed),
        }
    }
}

impl Screen {
    pub(super) fn return_unsent(&mut self) {
        let Some(ticket) = &self.desktop_delivery else {
            return;
        };
        let Some(key) = &ticket.start else {
            return;
        };
        if ticket.waiting() || ticket.phase == Delivery::Confirmed {
            return;
        }
        let cx = self.cx(Which::Prompt);
        self.parts[Which::Prompt as usize].desktop_return(key, &self.home, &cx);
    }
}
