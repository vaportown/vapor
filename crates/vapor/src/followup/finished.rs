// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] A direct answer can become evidence for the host only
//! after a full minute without any change. This check never issues input.

use super::*;
use vapor_proto::work::Completion;

const QUIET: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Finished {
    enabled: bool,
    pending: Option<Pending>,
}

struct Pending {
    proof: Reviewed,
    frame: FollowupFrame,
    activity: Option<(u64, u64)>,
}

pub(crate) enum FinishCheck {
    Start,
    Verify(Reviewed),
}

/// A single opportunity to compare the newly read transcript to the exact
/// exchange that the judge saw. Retain no reply text during the wait.
pub(crate) struct Reviewed([u8; 32]);

impl Reviewed {
    pub(crate) fn candidate(self, turn: &TurnSnapshot) -> Option<Completion> {
        if turn.has_active_background || self.0 != turn.evidence() {
            return None;
        }
        vapor_core::completion::candidate(
            turn.user_prompt.as_deref()?,
            &turn.assistant_response,
            true,
        )
    }
}

impl Finished {
    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn review(&mut self, frame: FollowupFrame, turn: &TurnSnapshot) {
        if self.enabled
            && turn.earlier_requests.is_empty()
            && turn.user_prompt.as_deref().is_some_and(|request| {
                !request.trim().is_empty()
                    && !is_vapor_automated_prompt(request)
                    && !vapor_core::followup::is_question_reply(request)
                    && !vapor_providers::stage::is_recap_prompt(request)
            })
            && !turn
                .recent_turns
                .iter()
                .any(|t| t.role == "user" && vapor_core::followup::is_question_reply(&t.text))
        {
            self.pending = Some(Pending {
                proof: Reviewed(turn.evidence()),
                frame,
                activity: None,
            });
        }
    }

    pub(super) fn observe(&mut self, turn: &TurnSnapshot) {
        self.pending
            .take_if(|p| turn.has_active_background || p.proof.0 != turn.evidence());
    }
}

impl AutoFollowup {
    pub(crate) fn capture_finished(&mut self, enabled: bool) {
        self.finished.enabled = enabled;
        self.finished.cancel();
    }

    pub(crate) fn checking_finish(&self) -> bool {
        self.finished.pending.is_some()
    }

    /// The host supplies its all-input and output generations only on a
    /// verified idle frame. Any gap permanently retires this verdict.
    pub(crate) fn finish_check(
        &mut self,
        frame: FollowupFrame,
        activity: Option<(u64, u64)>,
    ) -> Option<FinishCheck> {
        let mut pending = self.finished.pending.take()?;
        let activity = activity?;
        if !self.enabled
            || !self.is_quiet()
            || self.typed.is_some()
            || self.needs_input.is_some()
            || !frame.policy.known
            || !frame.policy.enabled
            || frame.policy != pending.frame.policy
            || frame.selection_generation != pending.frame.selection_generation
            || frame.screen_epoch != pending.frame.screen_epoch
            || frame.blocked
            || !frame.idle_non_modal
            || !frame.screen_settled
            || frame.seen.working
            || !frame.seen.at_empty_prompt
            || !frame.seen.clear_to_submit
        {
            return None;
        }
        let Some(start) = pending.activity else {
            pending.activity = Some(activity);
            pending.frame = frame;
            self.finished.pending = Some(pending);
            return Some(FinishCheck::Start);
        };
        if activity != start {
            return None;
        }
        if frame
            .seen
            .now
            .saturating_duration_since(pending.frame.seen.now)
            < QUIET
        {
            self.finished.pending = Some(pending);
            return None;
        }
        Some(FinishCheck::Verify(pending.proof))
    }
}
