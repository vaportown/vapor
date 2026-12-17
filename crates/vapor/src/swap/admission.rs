// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only an empty, ready client can take over. A failed launch can be
//! retried once before the original session falls back to its reset timer.

use super::*;

pub(super) enum AdmissionResult {
    Admitted,
    ModelChange,
    Limited(String),
    TimedOut,
    Exited,
}

/// Waits for a replacement client to reach an empty prompt. It is not attached to the host
/// terminal yet, so nothing but this loop can answer its capability query or the folder
/// question it asks at launch.
pub(super) fn wait_for_replacement_admission(
    rep: &mut LivePty,
    timeout: Duration,
    gate: &SessionApproval,
    mut answerer: FolderAnswerer,
) -> AdmissionResult {
    let mut deadline = Instant::now() + timeout;
    let mut view = ScreenView::default();
    let mut last = Instant::now();
    let admitted_policy = gate.current();
    let mut starting = true;

    loop {
        let now = Instant::now();
        // The time spent looking up the login the copy question may be answered for is
        // not the client's: the deadline moves by it. The lookup ends on its own timeout.
        if rep.copier.awaits_login() {
            deadline += now.saturating_duration_since(last);
        }
        last = now;
        if now >= deadline {
            return AdmissionResult::TimedOut;
        }
        let remaining = deadline.saturating_duration_since(now).min(POLL_INTERVAL);

        match rep.rx.recv_timeout(remaining) {
            Ok(PtyEvent::Output(chunk)) => {
                rep.absorb(&chunk, true);
                view = ScreenView::read(rep);
                // A later clear must not turn an earlier choice, draft or
                // working client into an interrupted startup.
                starting &= matches!(
                    view.classification,
                    ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
                        | ScreenClassification::Codex(CodexState::Unknown)
                        | ScreenClassification::Antigravity(AntigravityState::Unknown)
                ) && !view.model_change
                    && rep.native_activity() == SessionActivity::Idle
                    && rep.delivery_refusal(false, false).is_none();
            }
            Ok(PtyEvent::Wake) => {}
            Ok(PtyEvent::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                // One read may include work or a question followed by a
                // clear. On a fresh VT, each non-space cell requires one
                // change. Overwrites, erases and scrolling cost extra.
                // Check once at EOF. Native progress also survives idle.
                let drawn = rep
                    .screen
                    .grid()
                    .iter()
                    .flatten()
                    .filter(|&&ch| ch != ' ')
                    .count();
                return if starting
                    && rep.native_progress.is_none()
                    && rep.native_dialog_progress.is_none()
                    && rep.screen.frame_complete()
                    && rep.screen.screen_epoch() == drawn as u64
                {
                    AdmissionResult::Exited
                } else {
                    AdmissionResult::TimedOut
                };
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        let now = Instant::now();
        rep.observe_launch_choice(gate, &view, 0);
        let permitted = gate.if_current(admitted_policy, || {
            rep.answer_folder(now, &mut answerer, view.folder_question.as_ref(), None);
            rep.answer_copy(now, view.account_copy.as_ref(), None);
        });
        // No person can answer on the hidden terminal. Wait for a redraw
        // after Enter and consume any newer output before giving up.
        let cannot_answer_folder = view.folder_question.is_some()
            && !answerer.engaged()
            && !answerer.answered()
            && rep.output_current();
        if (permitted.is_none() && (view.folder_question.is_some() || view.account_copy.is_some()))
            || cannot_answer_folder
            || (view.account_copy.is_some() && rep.copier.left_to_person().is_some())
        {
            rep.choice_audit.waiting();
            return AdmissionResult::TimedOut;
        }
        // This client has no attached terminal for the person to decide in.
        // Decline the handoff without approving a switch or charging a limit.
        if view.person_question() && rep.output_current() {
            return AdmissionResult::TimedOut;
        }
        if view.model_change || is_codex_warning(view.classification) {
            if rep.output_current() {
                return AdmissionResult::ModelChange;
            }
            continue;
        }
        if view.account_copy.is_some() {
            // Nobody else will answer it: a replacement left to wait cannot take over.
            if !rep.copier.enabled() {
                return AdmissionResult::TimedOut;
            }
            continue;
        }
        if view.folder_question.is_some() {
            continue;
        }
        if let Some(reason) = is_limit_state(view.classification) {
            return AdmissionResult::Limited(reason.to_string());
        }
        if view.at_empty_prompt && rep.delivery_refusal(false, false).is_none() {
            return AdmissionResult::Admitted;
        }
    }
}

/// Lives on the original limit latch, across redraws and pool changes.
/// A retry always re-enters normal selection and admission. It cannot
/// send input to a previous replacement or claim a second reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum StartupRetry {
    #[default]
    Available,
    Scheduled,
    Spent,
}

impl StartupRetry {
    pub(super) fn schedule(&mut self, waiting: &mut Park, misses: &[(String, SwitchMiss)]) -> bool {
        if *self != Self::Available
            || !misses
                .iter()
                .any(|(_, miss)| *miss == SwitchMiss::StartupFailed)
            || misses
                .iter()
                .any(|(_, miss)| matches!(miss, SwitchMiss::DidNotStart | SwitchMiss::ModelChange))
        {
            return false;
        }
        *self = Self::Scheduled;
        waiting.rewalk_at = waiting
            .rewalk_at
            .min(Instant::now() + Duration::from_secs(3));
        true
    }

    /// Attribute only a walk that actually started. Input or recovery can
    /// withdraw the wait before the timer or a capacity update wakes it.
    pub(super) fn take(&mut self) -> bool {
        if *self != Self::Scheduled {
            return false;
        }
        *self = Self::Spent;
        true
    }
}
