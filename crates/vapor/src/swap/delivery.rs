// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Observe a handoff after Enter. A cleared editor can precede either work
//! or a silent loss. This check has no write access to the replacement.

use super::{
    CompletedTurnRead, FailureReader, LivePty, Pace, PendingHandoff, PromptDelivery, ProviderKind,
    PtyEvent, RecoveryOutcome, ScreenView, SessionActivity, at_work, codex, codex_completed_turn,
    health::{RecoveryWatch, Switch, SwitchReceipt},
    is_limit_state, offers_paid_usage, read_turn_tail, typed_input, unix_ms,
};
use std::path::Path;
use std::sync::mpsc;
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
    expires: Option<Instant>,
    receipt: Option<SwitchReceipt>,
    warned: bool,
}

// spec[impl session.rotation.at-limit] spec[impl health.sample.evidence]
impl DeliveryCheck {
    /// Only a single handoff may be associated with a later response. A
    /// second queued prompt would make attribution ambiguous.
    pub(super) fn after(
        mut watch: RecoveryWatch,
        timing: &mut Switch<'_>,
        delivery: PromptDelivery,
        active: &LivePty,
        pace: Pace,
        single: bool,
    ) -> Option<Box<Self>> {
        use RecoveryOutcome::*;
        let now = Instant::now();
        timing.delivery(delivery);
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
                    if single {
                        timing.observed(outcome);
                    }
                    outcome
                } else if single {
                    watch.note(Submitted, now);
                    let notify = now + pace.answer_grace * 2;
                    return Some(Box::new(Self {
                        watch,
                        next: now,
                        notify,
                        expires: Some(notify + pace.idle_recheck * 4),
                        receipt: timing.await_receipt(),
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
    } else if view.dialog.is_some() {
        // The panel takes priority in the status bar. Its appearance
        // proves neither delivery nor withdrawal. Keep looking for a
        // receipt and restore any warning when it disappears.
        None
    } else if view.folder_question.is_some()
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

impl LivePty {
    /// Claude can consume Enter before displaying the first draft. A fresh
    /// session with no log is the only one eligible for that compatibility
    /// retry. Check again at the writer lock. Even an incomplete log might
    /// already contain the accepted prompt.
    pub(super) fn may_retry_first_echo(&self) -> bool {
        if self.provider != super::ProviderKind::Claude || self.resumed.is_some() {
            return false;
        }
        let reader = FailureReader::new(self, &self.cwd);
        let (Some(root), Some((id, false))) = (&reader.config_dir, reader.claude_session()) else {
            return false;
        };
        if !vapor_providers::trail::uuid(&id) || self.native_id.as_ref() != Some(&id) {
            return false;
        }
        let path = root
            .join("projects")
            .join(super::claude::slug_for_cwd(&self.cwd))
            .join(format!("{id}.jsonl"));
        std::fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    }
}

/// A confirmed switch retains its bundle for another limit. Only an open
/// delivery check withholds the empty prompt from the Mission tracker.
pub(super) fn handoff_verification_pending(pending: Option<&PendingHandoff>) -> bool {
    pending.is_some_and(|handoff| handoff.check.is_some())
}

impl PendingHandoff {
    pub(super) fn finish_check(&mut self, outcome: RecoveryOutcome) {
        if let Some(mut check) = self.check.take() {
            let now = Instant::now();
            if outcome == RecoveryOutcome::Started
                && let Some(receipt) = check.receipt
            {
                receipt.confirm(now);
            }
            check.watch.note(outcome, now);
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
        if check.expires.is_some_and(|expires| now >= expires) {
            check.watch.overdue(now);
            check.expires = None;
        }
        // After the ordinary window a spinner alone may belong to a later
        // turn. Keep checking the exact receipt at idle cadence, without
        // resubmitting anything or delaying a new limit or person input.
        let overdue = check.expires.is_none();
        let mut outcome = screen_outcome(active, view)
            .filter(|seen| !overdue || *seen != RecoveryOutcome::Started);
        // The client can repaint a stale copy of the draft even after
        // logging the answer. An exact receipt is sufficient to close this
        // observation. The independent editor checks still govern all input.
        if outcome.is_none() && now >= check.next && active.output_current() {
            let delay = if overdue {
                pace.idle_recheck
            } else if warned {
                pace.output_quiet * 5
            } else {
                pace.output_quiet
            };
            check.next = now + delay.max(Duration::from_millis(50));
            let read = reader.read_completed_turn(active.last_change);
            if matches!(read, CompletedTurnRead::Pending) {
                check.next = now + pace.output_quiet;
            }
            if let CompletedTurnRead::Found(turn) = read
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
        Notice::Unchanged
    }
}

/// Only one scan at a time. Keep reads of a long rollout off the PTY
/// input loop. Recheck the active file and its current revision on wake,
/// even if the client has not drawn another frame.
#[derive(Default)]
pub(super) struct RolloutValidation {
    checked: codex::RolloutCheck,
    pending: Option<mpsc::Receiver<std::io::Result<codex::RolloutCheck>>>,
}

impl RolloutValidation {
    pub(super) fn completed(
        &mut self,
        path: &Path,
        wake: &mpsc::Sender<PtyEvent>,
    ) -> CompletedTurnRead {
        use std::task::Poll;
        let Ok(window) = read_turn_tail(ProviderKind::Codex, path) else {
            return CompletedTurnRead::NotCompleted;
        };
        if !window.records().ends_with('\n') {
            return CompletedTurnRead::NotCompleted;
        }
        if let Some(scan) = &self.pending {
            match scan.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return CompletedTurnRead::Pending,
                Ok(Ok(checked)) => self.checked = checked,
                _ => {
                    self.pending = None;
                    return CompletedTurnRead::NotCompleted;
                }
            }
            self.pending = None;
        }
        match window.checked(&self.checked) {
            Poll::Ready(tail) => match tail.and_then(codex_completed_turn) {
                Some(turn) => CompletedTurnRead::Found(turn),
                None => CompletedTurnRead::NotCompleted,
            },
            Poll::Pending => {
                let (tx, rx) = mpsc::sync_channel(1);
                let path = path.to_owned();
                let wake = wake.clone();
                let mut checked = std::mem::take(&mut self.checked);
                let scan = std::thread::Builder::new()
                    .name("vapor-turn-history".into())
                    .spawn(move || {
                        let result = checked.refresh(&path).map(|()| checked);
                        if tx.send(result).is_ok() {
                            let _ = wake.send(PtyEvent::Wake);
                        }
                    });
                if scan.is_err() {
                    return CompletedTurnRead::NotCompleted;
                }
                self.pending = Some(rx);
                CompletedTurnRead::Pending
            }
        }
    }
}
