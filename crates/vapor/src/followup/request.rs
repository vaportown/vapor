// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [settings.now] A client's recent history can hold only progress messages.
//! Carry the reviewed request through an Enter we wrote and its exact reply.

use super::*;
use vapor_core::{followup::is_question_reply, secrets::redact_secrets};

pub(super) struct Request {
    before: String,
    instructions: Vec<String>,
    choices: Vec<PublicTurn>,
}

pub(super) struct Sent {
    request: Box<Request>,
    line: String,
    at_ms: u64,
    reply: Option<String>,
}

impl Request {
    /// Only after the redacted exchange has fit the review budget.
    pub(super) fn capture(turn: &TurnSnapshot) -> Option<Box<Self>> {
        let instructions: Vec<_> = turn
            .earlier_requests
            .iter()
            .chain(&turn.user_prompt)
            .filter(|s| {
                !s.trim().is_empty() && !is_vapor_automated_prompt(s) && !is_question_reply(s)
            })
            .map(|s| redact_secrets(s))
            .collect();
        if instructions.is_empty() {
            return None;
        }
        let choices = choices(turn).collect();
        Some(Box::new(Self {
            before: turn.id.clone(),
            instructions,
            choices,
        }))
    }

    pub(super) fn submitted(self: Box<Self>, line: String, at_ms: u64) -> Sent {
        Sent {
            request: self,
            line,
            at_ms,
            reply: None,
        }
    }
}

fn is_choice(t: &PublicTurn) -> bool {
    t.role == "user" && is_question_reply(&t.text)
}

fn choices(turn: &TurnSnapshot) -> impl Iterator<Item = PublicTurn> {
    turn.recent_turns
        .iter()
        .filter(|t| is_choice(t))
        .map(|t| PublicTurn {
            role: t.role.clone(),
            text: redact_secrets(&t.text),
        })
}

// Claude can retain the entire form history. Other readers can retain
// a suffix. Match only adjacent overlap, so A, B, A survives.
fn overlap(saved: &[PublicTurn], current: &[PublicTurn]) -> usize {
    // Keep the comparison bounded before a large recap reaches the review
    // budget. An overlong original will fail that check in full.
    const LIMIT: usize =
        vapor_core::followup::MAX_CONTEXT_CHARS / "<send_user_message_question_reply>".len();
    let prior: Vec<_> = saved
        .iter()
        .filter(|t| is_choice(t))
        .take(LIMIT + 1)
        .collect();
    if prior.len() > LIMIT {
        return 0;
    }
    let current: Vec<_> = current.iter().take(prior.len()).collect();
    (1..=current.len())
        .rev()
        .find(|&n| prior.ends_with(&current[..n]))
        .unwrap_or(0)
}

/// An inbox reply or a recap can add choices but not replace the history
/// of the exchange being reviewed.
pub(super) fn restore_history(saved: &[PublicTurn], received: &mut Vec<PublicTurn>) {
    received.retain(is_choice);
    let common = overlap(saved, received);
    received.splice(..common, saved.iter().cloned());
}

impl Sent {
    fn matches(&self, turn: &TurnSnapshot) -> bool {
        turn.id != self.request.before
            && self.reply.as_ref().is_none_or(|id| *id == turn.id)
            && can_follow(turn.at_ms, self.at_ms)
            && turn.user_prompt.as_deref() == Some(self.line.as_str())
            && turn.earlier_requests.is_empty()
            && !turn.from_screen_tail
    }

    pub(super) fn request_for_work(&self, turn: &TurnSnapshot) -> Option<&str> {
        self.request
            .instructions
            .last()
            .filter(|_| self.matches(turn))
            .map(String::as_str)
    }

    /// Bind once per submission, including retries and amendments. Extend
    /// only the review copy so the transcript digest stays reproducible.
    pub(super) fn include(&mut self, turn: &mut TurnSnapshot) {
        if !self.matches(turn) {
            return;
        }
        self.reply = Some(turn.id.clone());
        turn.earlier_requests.clone_from(&self.request.instructions);
        let saved = &self.request.choices;
        let current: Vec<_> = choices(turn).take(saved.len()).collect();
        let common = overlap(saved, &current);
        turn.recent_turns
            .splice(..0, saved[..saved.len() - common].iter().cloned());
    }
}
