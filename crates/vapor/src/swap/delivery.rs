// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Observe a handoff after Enter. A cleared editor can precede either work
//! or a silent loss. This check has no write access to the replacement.

use super::{
    CompletedTurnRead, FailureReader, LivePty, Pace, PendingHandoff, PromptDelivery,
    RecoveryOutcome, ScreenView, SessionActivity, at_work, health::RecoveryWatch, is_limit_state,
    offers_paid_usage, typed_input, unix_ms,
};
use std::time::{Duration, Instant};

/// Changes to the notice owned by this check. No other hold can be cleared.
pub(super) enum Notice {
    Unchanged,
    Show,
    Clear,
}

pub(super) struct DeliveryCheck {
    watch: RecoveryWatch,
    next: Instant,
    notify: Instant,
    expires: Instant,
    warned: bool,
}

// spec[impl session.rotation.at-limit] spec[impl health.sample.evidence]
impl DeliveryCheck {
    /// Only a single handoff may be associated with a later response. A
    /// second queued prompt would make attribution ambiguous.
    pub(super) fn after(
        mut watch: RecoveryWatch,
        delivery: PromptDelivery,
        active: &LivePty,
        pace: Pace,
        single: bool,
    ) -> Option<Box<Self>> {
        use RecoveryOutcome::*;
        let now = Instant::now();
        let outcome = match delivery {
            PromptDelivery::Limited { .. } | PromptDelivery::PaidAfterEnter => Limited,
            PromptDelivery::PersonTook { .. } => Withdrawn,
            PromptDelivery::LeftInEditor => Failed,
            PromptDelivery::EditorChanged { .. } | PromptDelivery::Refused(_) => Withheld,
            PromptDelivery::Withheld { .. } if offers_paid_usage(&active.screen) => Limited,
            PromptDelivery::Withheld { .. } => Withheld,
            PromptDelivery::Sent { .. } | PromptDelivery::Unconfirmed => {
                let view = ScreenView::read(active);
                if let Some(outcome) = screen_outcome(active, &view) {
                    outcome
                } else if single {
                    watch.note(Submitted, now);
                    let notify = now + pace.answer_grace * 2;
                    return Some(Box::new(Self {
                        watch,
                        next: now,
                        notify,
                        expires: notify + pace.idle_recheck * 4,
                        warned: false,
                    }));
                } else {
                    Unconfirmed
                }
            }
        };
        watch.note(outcome, now);
        None
    }
}

fn screen_outcome(active: &LivePty, view: &ScreenView) -> Option<RecoveryOutcome> {
    if !active.output_current()
        || !active.screen.frame_complete()
        || !active.screen.drawn_since_resize()
    {
        return None;
    }
    if is_limit_state(view.classification).is_some() || offers_paid_usage(&active.screen) {
        Some(RecoveryOutcome::Limited)
    } else if view.dialog.is_some()
        || view.folder_question.is_some()
        || view.account_copy.is_some()
        || view.approval.is_some()
        || active.native_activity() == SessionActivity::NeedsYou
    {
        Some(RecoveryOutcome::Withdrawn)
    } else if at_work(view.classification) || active.native_activity() == SessionActivity::Working {
        Some(RecoveryOutcome::Started)
    } else {
        None
    }
}

impl PendingHandoff {
    pub(super) fn finish_check(&mut self, outcome: RecoveryOutcome) {
        if let Some(mut check) = self.check.take() {
            check.watch.note(outcome, Instant::now());
        }
    }

    /// Allow a slow writer to catch up even after displaying the saved
    /// handoff. Never paste again or interpret another turn as a receipt.
    pub(super) fn verify(
        &mut self,
        active: &LivePty,
        view: &ScreenView,
        reader: &mut FailureReader,
        now: Instant,
        pace: Pace,
    ) -> Notice {
        let Some(check) = &mut self.check else {
            return Notice::Unchanged;
        };
        let warned = check.warned;
        let mut outcome = screen_outcome(active, view);
        if outcome.is_none() && now >= check.next && view.at_empty_prompt && active.output_current()
        {
            let delay = if warned {
                pace.output_quiet * 5
            } else {
                pace.output_quiet
            };
            check.next = now + delay.max(Duration::from_millis(50));
            if let CompletedTurnRead::Found(turn) = reader.read_completed_turn(active.last_change)
                && turn.at_ms >= unix_ms(active.started_at)
                && !turn.assistant_response.trim().is_empty()
                && turn.user_prompt.as_deref()
                    == Some(typed_input::join_lines(&self.bundle.continuation_prompt).as_str())
            {
                outcome = Some(RecoveryOutcome::Started);
            }
        }
        if let Some(outcome) = outcome {
            self.finish_check(outcome);
            return if warned {
                Notice::Clear
            } else {
                Notice::Unchanged
            };
        }
        if !warned && now >= check.notify {
            check.warned = true;
            return Notice::Show;
        }
        if now >= check.expires {
            self.finish_check(RecoveryOutcome::Unconfirmed);
        }
        Notice::Unchanged
    }
}
