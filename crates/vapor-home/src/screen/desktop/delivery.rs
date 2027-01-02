// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One in-memory notice for the numbered request that Home just made.
//! This observes the usual reply path. It cannot enqueue or retry a write.
use super::{Row, Screen, Which};
use serde::Serialize;
use vapor_core::presentation::{Delivery, DeliveryEvent};
use vapor_proto::home::{HomeReply, HomeRequest, LoginAct, Refusal};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Start,
    Answer,
    Reopen,
    Restored,
    Kept,
    Setting,
    Defaults,
    Reading,
    SignIn,
}

pub(in crate::screen) struct Ticket {
    number: u64,
    // Only an existing list row can disclose this session ID to a host.
    start: Option<String>,
    phase: Delivery,
    purpose: Purpose,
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
        let (purpose, start) = match request {
            HomeRequest::Start { key, .. } => (Purpose::Start, Some(key.clone())),
            HomeRequest::Answer { .. } => (Purpose::Answer, None),
            HomeRequest::Open { need: None, .. } => (Purpose::Reopen, None),
            HomeRequest::Set { confirm: false, .. } => (Purpose::Setting, None),
            HomeRequest::Set {
                confirm: true,
                local_model: None,
                ..
            } => (Purpose::Defaults, None),
            HomeRequest::Login {
                act: LoginAct::ReadAgain,
                ..
            } => (Purpose::Reading, None),
            HomeRequest::Login {
                act: LoginAct::SignIn | LoginAct::SignInPrivately,
                ..
            }
            | HomeRequest::AddLogin { .. } => (Purpose::SignIn, None),
            _ => return None,
        };
        Some(Self {
            number,
            purpose,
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
            HomeReply::Draft { .. } if self.purpose == Purpose::Reopen => DeliveryEvent::Done,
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

    // A valid Draft reply can still be declined by the prompt. Wait
    // until it has made that decision before reporting what changed.
    pub(in crate::screen) fn restored(&mut self, number: u64, accepted: bool) {
        if number == self.number
            && self.purpose == Purpose::Reopen
            && self.phase == Delivery::Confirmed
        {
            self.purpose = if accepted {
                Purpose::Restored
            } else {
                Purpose::Kept
            };
        }
    }

    pub(super) fn blocks_reopen(&self) -> bool {
        self.waiting()
            || matches!(
                self.purpose,
                Purpose::Reopen | Purpose::Restored | Purpose::Kept
            )
    }

    fn waiting(&self) -> bool {
        matches!(self.phase, Delivery::Waiting | Delivery::Interrupted)
    }

    pub(super) fn dismissible(&self) -> bool {
        self.phase
            .after(self.start.is_some(), DeliveryEvent::Dismiss)
            == Delivery::Idle
    }

    /// Only show the fixed result copy for this kind of save. Neither
    /// arbitrary service text nor another operation belongs in setup.
    pub(super) fn defaults_problem(&self) -> Option<(&'static str, &'static str)> {
        if self.purpose != Purpose::Defaults {
            return None;
        }
        let result = self.notice(&[]);
        result.problem.then_some((result.title, result.detail))
    }

    pub(super) fn notice(&self, rows: &[Row]) -> Notice {
        use Purpose::{Answer, Defaults, Kept, Reading, Reopen, Restored, Setting, SignIn, Start};
        let (title, detail) = match (self.purpose, self.phase) {
            (Reading, Delivery::Waiting) => (
                "Checking usage…",
                "Waiting for the local clients to report.",
            ),
            (SignIn, Delivery::Waiting) => {
                ("Opening sign-in…", "Waiting for Rex to open the pane.")
            }
            (Reading, Delivery::Confirmed) => (
                "Usage check finished",
                "Check the time shown beside the latest reading.",
            ),
            (SignIn, Delivery::Confirmed) => (
                "Sign-in opened",
                "Finish in the Rex pane, then return to Usage.",
            ),
            (Reading | SignIn, Delivery::Changed | Delivery::Declined) => (
                "Check the login",
                "The action was declined. Open Terminal for details.",
            ),
            (Reopen, Delivery::Waiting) => {
                ("Reopening session…", "Waiting for Rex or a saved request.")
            }
            (Reopen, Delivery::Confirmed) => (
                "Session opened in Rex",
                "The original request was not sent again.",
            ),
            (Restored, _) => (
                "Request restored",
                "There was no saved conversation. Review the request in your prompt before sending it.",
            ),
            (Kept, _) => (
                "Prompt unchanged",
                "Home couldn’t load the saved request into this prompt. Open Terminal for details.",
            ),
            (Reopen, Delivery::Changed | Delivery::Declined) => (
                "Session unavailable",
                "Check the session in Terminal before trying again.",
            ),
            (Start, Delivery::Waiting) => (
                "Starting session…",
                "Waiting for Home to confirm the start.",
            ),
            (Defaults, Delivery::Waiting) => (
                "Saving defaults…",
                "Waiting for Home to confirm your choices.",
            ),
            (Setting, Delivery::Waiting) => (
                "Saving setting…",
                "Waiting for Home to confirm your change.",
            ),
            (Answer, Delivery::Waiting) => (
                "Sending answer…",
                "Waiting for Home to confirm your answer.",
            ),
            (_, Delivery::Interrupted) => (
                "Waiting for confirmation",
                "The connection dropped. Check the result before trying again.",
            ),
            (Start, Delivery::Confirmed) => (
                "Session started",
                "You can open the session or keep working here.",
            ),
            (Defaults, Delivery::Confirmed) => {
                ("Defaults saved", "You can review them in Settings.")
            }
            (Setting, Delivery::Confirmed) => (
                "Setting saved",
                "The new value will appear when Settings refreshes.",
            ),
            (Answer, Delivery::Confirmed) => (
                "Answer accepted",
                "Your new-session prompt is still separate.",
            ),
            (Start, Delivery::Changed) => (
                "Start options changed",
                "Check the model and login before reviewing the prompt again.",
            ),
            (Defaults, Delivery::Changed | Delivery::Declined) => (
                "Defaults unchanged",
                "Check the current list in Settings or open Terminal for details.",
            ),
            (Setting, Delivery::Changed | Delivery::Declined) => (
                "Setting unchanged",
                "Check the current setting or open Terminal for details.",
            ),
            (Answer, Delivery::Changed) => (
                "Question changed or closed",
                "Check Needs you for the current question.",
            ),
            (Start, Delivery::Declined) => (
                "Start declined",
                "Review your prompt and login. Terminal has more details.",
            ),
            (Answer, Delivery::Declined) => (
                "Answer declined",
                "Check Needs you or open Terminal for details.",
            ),
            (Reopen, _) => (
                "Reopening unconfirmed",
                "Check Rex and Sessions before trying again. Home won’t repeat the request.",
            ),
            (SignIn, _) => (
                "Sign-in unconfirmed",
                "Check Rex and Needs you before opening another pane.",
            ),
            (Reading, _) => (
                "Usage check unconfirmed",
                "Check the time of the last reading before trying again.",
            ),
            (Start, _) => (
                "Start unconfirmed",
                "Check Sessions before trying again. Vapor will not resend the prompt automatically.",
            ),
            (Defaults, _) => (
                "Defaults unconfirmed",
                "Check Settings before trying again. Vapor will not repeat the save.",
            ),
            (Setting, _) => (
                "Save unconfirmed",
                "Check Settings before trying again. Vapor will not repeat this change.",
            ),
            (Answer, _) => (
                "Answer unconfirmed",
                "Check Needs you before trying again. Vapor will not resend the answer automatically.",
            ),
        };
        let session = self
            .start
            .as_ref()
            .filter(|id| self.phase == Delivery::Confirmed && rows.iter().any(|r| &r.id == *id))
            .cloned();
        Notice {
            title,
            detail,
            waiting: self.waiting(),
            session,
            problem: self.purpose == Kept
                || !matches!(self.phase, Delivery::Waiting | Delivery::Confirmed),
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
