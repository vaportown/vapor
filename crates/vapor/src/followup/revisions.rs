// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A completed message can grow after its first review. Only the most
//! recent direct exchange can reopen. A write retires the whole message.

use super::*;
use sha2::{Digest, Sha256};

/// Bound the extra reviews even if a broken client repeatedly changes
/// a message while claiming that it is complete.
const MAX_REVISIONS: usize = 3;

#[derive(Default)]
pub(super) struct Revisions {
    request: [u8; 32],
    at_ms: u64,
    answers: Vec<[u8; 32]>,
}

impl Revisions {
    fn request(turn: &TurnSnapshot) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(turn.earlier_requests.len().to_le_bytes());
        hash.update([u8::from(turn.user_prompt.is_some())]);
        for part in std::iter::once(&turn.id)
            .chain(&turn.earlier_requests)
            .chain(&turn.user_prompt)
            .chain(
                turn.recent_turns
                    .iter()
                    .filter(|t| {
                        t.role == "user" && vapor_core::followup::is_question_reply(&t.text)
                    })
                    .map(|t| &t.text),
            )
        {
            hash.update(part.len().to_le_bytes());
            hash.update(part.as_bytes());
        }
        hash.finalize().into()
    }

    fn answer(turn: &TurnSnapshot) -> [u8; 32] {
        Sha256::digest(turn.assistant_response.trim().as_bytes()).into()
    }

    pub(super) fn can_review(&self, turn: &TurnSnapshot) -> bool {
        !self.answers.is_empty()
            && self.answers.len() < MAX_REVISIONS
            && turn.at_ms >= self.at_ms
            && self.request == Self::request(turn)
            && !self.answers.contains(&Self::answer(turn))
    }

    pub(super) fn observe(&mut self, turn: &TurnSnapshot) {
        self.at_ms = turn.at_ms;
        let request = Self::request(turn);
        if self.request != request {
            self.request = request;
            self.answers.clear();
        }
        if self.answers.len() < MAX_REVISIONS {
            let answer = Self::answer(turn);
            if !self.answers.contains(&answer) {
                self.answers.push(answer);
            }
        }
    }

    pub(super) fn retire(&mut self) {
        self.answers.clear();
    }
}
