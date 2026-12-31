// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A message can reach an idle session before the review of its answer finishes.
//! Keep the verified exchange in memory. A fresh review needs the exact reply
//! to the line this wrapper sent, and the new transcript guards both writes.

use super::*;
use sha2::{Digest, Sha256};
use vapor_proto::{InboxMessage, InboxSettle, work::Answer};

pub(super) struct Deferred {
    source: TurnSnapshot,
    progress: String,
    before: [u8; 32],
    prior_prompt: [u8; 32],
    prior_answer: [u8; 32],
    message_id: String,
    line: String,
    since_ms: u64,
    sent: bool,
}

impl Deferred {
    /// Only the host can identify a sibling. A person can type the same prefix.
    /// A side question gets its answer outside the conversation under review.
    fn accepts(message: &InboxMessage) -> bool {
        use vapor_core::landing::{Line, split_message_key};
        message.delivery_mode != vapor_proto::MessageDeliveryMode::BtwSideChat
            && message.selection_binding.is_none()
            && ((message
                .from_session
                .as_ref()
                .is_some_and(|id| !id.is_empty())
                && (message.id.starts_with("msg/") || message.id.starts_with("reply/")))
                || (split_message_key(&message.id)
                    .is_some_and(|(_, key)| Line::parse(key) == Some(Line::Merged))
                    && vapor_core::messaging::is_notice(&message.text)))
    }

    /// Each client can omit an earlier answer or request. When present, the
    /// last exchange must agree with the one seen before the inbox paste.
    fn matches_history(&self, history: &[PublicTurn]) -> bool {
        let mut prior = history.iter().rev().peekable();
        if let Some(answer) = prior.next_if(|t| t.role == "assistant")
            && Sha256::digest(answer.text.as_bytes())[..] != self.prior_answer
        {
            return false;
        }
        prior.next().is_none_or(|p| {
            p.role != "user" || Sha256::digest(p.text.as_bytes())[..] == self.prior_prompt
        })
    }

    /// Preserve all of the person's conditions together. Help from another
    /// session counts only as progress, and cannot add instructions.
    fn join(&self, turn: &mut TurnSnapshot) -> Option<String> {
        // Native readers append matched form replies after the history.
        // Keep all of those choices, but compare only the preceding exchange.
        let history_len = turn
            .recent_turns
            .iter()
            .rposition(|t| t.role != "user" || !vapor_core::followup::is_question_reply(&t.text))
            .map_or(0, |i| i + 1);
        if !self.sent
            || !can_follow(turn.at_ms, self.since_ms)
            || turn.id == self.source.id
            || !turn.earlier_requests.is_empty()
            || turn.user_prompt.as_deref() != Some(self.line.as_str())
            || turn.has_pending_question
            || turn.has_active_background
            || turn.from_screen_tail
            || !self.matches_history(&turn.recent_turns[..history_len])
        {
            return None;
        }
        let source = &self.source;
        turn.user_prompt.clone_from(&source.user_prompt);
        turn.earlier_requests.clone_from(&source.earlier_requests);
        let choices = turn.recent_turns.split_off(history_len);
        turn.recent_turns.clone_from(&source.recent_turns);
        turn.recent_turns.extend(choices);
        // Do not use a delimiter that an answer can supply itself.
        let reply = std::mem::replace(
            &mut turn.assistant_response,
            source.assistant_response.clone(),
        );
        Some(if self.progress.is_empty() {
            reply
        } else {
            format!("{}\n\n{reply}", self.progress)
        })
    }
}

/// A client can append to the same message. Remember the answer that
/// produced the suggestions, without keeping the conversation text.
#[derive(Default)]
pub(super) struct Answers {
    pub(super) enabled: bool,
    seen: VecDeque<[u8; 32]>,
    next: Option<Answer>,
}

impl AutoFollowup {
    /// A late receipt must not become a new request after the wait expires
    /// or a different message interrupts the review.
    fn remember_progress(&mut self, line: &str) {
        let digest = Sha256::digest(line.as_bytes()).into();
        if self.progress_lines.back() != Some(&digest) {
            if self.progress_lines.len() >= MAX_REMEMBERED_TURNS {
                self.progress_lines.pop_front();
            }
            self.progress_lines.push_back(digest);
        }
    }

    fn progress_only(&self, turn: &TurnSnapshot) -> bool {
        turn.user_prompt.as_deref().is_some_and(|prompt| {
            !self.progress_lines.is_empty()
                && self
                    .progress_lines
                    .contains(&Sha256::digest(prompt.as_bytes()).into())
        })
    }

    /// The inbox won the final claim before a paste. No byte was written.
    /// Only the reviewed transcript can resume, never the verdict or draft.
    pub(crate) fn inbox_preempted_paste(&mut self, message: Option<&InboxMessage>) {
        if let Some(paste) = self.pending_paste.take()
            && paste.enters == 0
            && paste.transcript.is_some()
            && message.is_some_and(Deferred::accepts)
        {
            self.deferred = paste.deferred;
            self.review_evidence = paste.transcript;
            self.last_followup_ms = paste.previous_ms;
            self.consecutive = self.consecutive.saturating_sub(1);
            self.typed = None;
        }
        self.withheld();
    }

    /// Give a missing receipt at least one ordinary transcript recheck.
    /// Only time at the empty, settled prompt counts toward this wait.
    pub(super) fn expire_message(&mut self, idle: Duration) -> bool {
        if self.deferred.as_ref().is_some_and(|d| d.sent)
            && self.retry.is_none()
            && idle >= self.pace.idle_settle + self.pace.idle_recheck + self.pace.answer_grace * 2
        {
            self.clear_review();
            self.turn_seen = false;
            return true;
        }
        false
    }

    pub(crate) fn capture_answers(&mut self, enabled: bool) {
        self.answers.enabled = enabled;
    }

    pub(crate) fn take_answer(&mut self) -> Option<Answer> {
        self.answers.next.take()
    }

    // [work.request]
    pub(super) fn observe_answer(&mut self, turn: &TurnSnapshot) {
        if !self.answers.enabled || !self.verified(turn) || self.progress_only(turn) {
            return;
        }
        let Some(prompt) = turn.user_prompt.as_deref() else {
            return;
        };
        let person = |s: &&str| {
            !s.trim().is_empty()
                && !is_vapor_automated_prompt(s)
                && !vapor_core::followup::is_question_reply(s)
        };
        let request = std::iter::once(prompt)
            .chain(turn.earlier_requests.iter().rev().map(String::as_str))
            .find(person)
            .or_else(|| {
                if prompt.starts_with(vapor_core::followup::FOLLOWUP_PREFIX) {
                    return self.sent_request.as_ref()?.request_for_work(turn);
                }
                prompt
                    .starts_with(vapor_providers::interrupted::CONTINUE_PROMPT)
                    .then(|| {
                        turn.recent_turns
                            .iter()
                            .rev()
                            .filter(|t| t.role == "user")
                            .map(|t| t.text.as_str())
                            .find(person)
                    })?
            });
        let Some(request) = request else { return };
        let mut hash = Sha256::new();
        for part in [turn.id.as_str(), request, turn.assistant_response.trim()] {
            hash.update(part.len().to_le_bytes());
            hash.update(part.as_bytes());
        }
        let revision = hash.finalize().into();
        if self.answers.seen.contains(&revision) {
            return;
        }
        if self.answers.seen.len() >= MAX_REMEMBERED_TURNS {
            self.answers.seen.pop_front();
        }
        self.answers.seen.push_back(revision);
        self.answers.next = vapor_core::obligations::extract(request, &turn.assistant_response);
        if let Some(answer) = &mut self.answers.next {
            let mut key = [0; 16];
            key.copy_from_slice(&Sha256::digest(turn.id.as_bytes())[..16]);
            answer.source = Some(key);
        }
    }

    pub(super) fn verified(&self, turn: &TurnSnapshot) -> bool {
        !turn.from_screen_tail
            && turn.at_ms != 0
            && turn.at_ms >= self.client_started_ms
            && !turn.has_active_background
            && !turn.has_pending_question
            && !turn.assistant_response.trim().is_empty()
    }

    /// The editor belongs to the inbox. Drop the verdict immediately, but
    /// keep the digest so only the same answer can wait for this message.
    pub(crate) fn yield_to_message(&mut self, message: &InboxMessage) {
        self.revisions.retire();
        self.finished.cancel();
        if !Deferred::accepts(message) || self.recap.is_some() {
            self.deferred = None;
            return;
        }
        self.pending_judge = None;
        self.retry = None;
    }

    /// Called before the first byte of the inbox paste. A slow transcript
    /// gets a short chance to catch up, without holding the inbox indefinitely.
    pub(crate) fn before_message(
        &mut self,
        message: &InboxMessage,
        frame: FollowupFrame,
        read_turn: &mut dyn FnMut() -> TurnRead,
    ) -> bool {
        self.yield_to_message(message);
        let s = frame.seen;
        if !self.turn_seen
            || (!self.enabled && !self.answers.enabled)
            || s.working
            || !s.at_empty_prompt
            || !s.clear_to_submit
            || frame.blocked
            || !frame.screen_settled
            || self
                .last_selection_generation
                .is_some_and(|g| g != frame.selection_generation)
            || self.recap.is_some()
            || self.pending_paste.is_some()
            || !Deferred::accepts(message)
        {
            self.deferred = None;
            self.inbox_read_until = None;
            return false;
        }
        if self.deferred.is_some() || self.review_evidence.is_some() {
            self.remember_progress(&message.text);
        }
        // A completed transcript can lag the screen by an entire reply.
        // The pre-message row isn't evidence of the reply to the first line.
        let ready = match read_turn() {
            TurnRead::Ready(turn) => {
                let evidence = turn.evidence();
                let previous = self
                    .deferred
                    .as_ref()
                    .is_some_and(|d| d.sent && d.before == evidence);
                (!previous).then_some((turn, evidence))
            }
            TurnRead::Pending | TurnRead::None => None,
        };
        let Some((mut turn, evidence)) = ready else {
            let end = self
                .inbox_read_until
                .get_or_insert(s.now + self.pace.answer_grace);
            if s.now < *end {
                return true;
            }
            self.inbox_read_until = None;
            self.clear_review();
            return false;
        };
        self.inbox_read_until = None;
        self.observe_answer(&turn);
        if let Some(d) = &self.deferred
            && !d.sent
            && d.message_id == message.id
        {
            // The previous write was refused before any bytes reached the client.
            if !self.verified(&turn) || evidence != d.before || !frame.policy.enabled {
                self.deferred = None;
            }
            return false;
        }
        let previous = self.deferred.take();
        let reviewed = self.review_evidence;
        self.clear_review();
        if !self.enabled
            || !frame.policy.enabled
            || !self.verified(&turn)
            || reviewed.is_some_and(|expected| expected != evidence)
            || (self.is_evaluated(&turn.id)
                && self.needs_input != Some(evidence)
                && reviewed != Some(evidence))
        {
            return false;
        }
        let Some(prompt) = turn.user_prompt.as_deref() else {
            return false;
        };
        let prior_prompt = Sha256::digest(prompt.as_bytes()).into();
        let prior_answer = Sha256::digest(turn.assistant_response.as_bytes()).into();
        let mut progress = String::new();
        if let Some(previous) = previous {
            let Some(joined) = previous.join(&mut turn) else {
                self.remember_evaluated(turn.id);
                return false;
            };
            progress = joined;
        } else if self.needs_input != Some(evidence)
            && (prompt.trim().is_empty()
                || vapor_providers::stage::is_recap_prompt(prompt)
                || (is_vapor_automated_prompt(prompt)
                    && !prompt.starts_with(vapor_core::followup::FOLLOWUP_PREFIX)
                    && turn.earlier_requests.is_empty()))
        {
            return false;
        }
        if turn
            .user_prompt
            .as_deref()
            .is_some_and(|s| !is_vapor_automated_prompt(s))
        {
            self.consecutive = 0;
        }
        self.remember_evaluated(turn.id.clone());
        if self.consecutive >= self.max_consecutive
            || turn
                .assistant_response
                .chars()
                .chain(progress.chars())
                .count()
                > vapor_core::followup::MAX_REVIEW_CHARS
        {
            return false;
        }
        // Once the inbox takes the editor, later receipts have their own
        // identity. Bind any preceding automatic request before that happens.
        if let Some(sent) = &mut self.sent_request {
            sent.include(&mut turn);
        }
        self.remember_progress(&message.text);
        self.deferred = Some(Box::new(Deferred {
            source: turn,
            progress,
            before: evidence,
            prior_prompt,
            prior_answer,
            message_id: message.id.clone(),
            line: message.text.clone(),
            since_ms: s.now_ms,
            sent: false,
        }));
        false
    }

    pub(crate) fn message_settled(&mut self, id: &str, outcome: &str) {
        if let Some(d) = &mut self.deferred
            && d.message_id == id
        {
            if matches!(outcome, InboxSettle::SENT | InboxSettle::NOTIFIED) {
                d.sent = true;
            } else {
                self.deferred = None;
            }
        }
    }

    pub(super) fn resume_message(
        &mut self,
        turn: &mut TurnSnapshot,
        latest: [u8; 32],
    ) -> Option<String> {
        if let Some(deferred) = &self.deferred {
            if let Some(progress) = deferred.join(turn) {
                if self.needs_input.is_none() {
                    return Some(progress);
                }
                // A status message can't make a decision for the person.
                self.needs_input = Some(latest);
                self.deferred = None;
            } else {
                self.clear_review();
                self.needs_input = None;
            }
        } else if !self.progress_only(turn) {
            return Some(String::new());
        }
        self.remember_evaluated(turn.id.clone());
        None
    }
}
