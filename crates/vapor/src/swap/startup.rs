// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [approvals.judge] One reader for the foreground client and a replacement
//! that has no terminal of its own yet.

use super::*;
use crate::autopilot::LaunchAnswerer;
use vapor_vt::{StartupPage, StartupScreen};

/// In a replacement only input since the switch began counts.
pub(super) enum Input<'a> {
    Foreground(MenuSelection<'a>),
    Original(MenuSelection<'a>),
}

pub(super) struct Setup {
    answer: LaunchAnswerer<StartupPage>,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Phase {
    Initial,
    AwaitingNotice(SessionPolicy),
    Reading(SessionPolicy),
    Finished,
}

impl Setup {
    pub(super) fn new(folder: &FolderAnswerer) -> Self {
        Self {
            answer: LaunchAnswerer::at_launch(folder),
            phase: Phase::Initial,
        }
    }

    pub(super) fn answering(&self, now: Instant) -> bool {
        !matches!(self.phase, Phase::Finished) && self.answer.answering(now)
    }

    /// A replacement may draw the page before the setup notice, or end
    /// the notice before erasing the page we confirmed. Give the latter
    /// only the answer's original grace period, without sending another key.
    pub(super) fn handling_page(&self, now: Instant) -> bool {
        match self.phase {
            Phase::AwaitingNotice(_) => true,
            Phase::Finished => self.answer.answered() && self.answer.answering(now),
            _ => self.answer.answering(now),
        }
    }

    pub(super) fn finish(&mut self) {
        self.phase = Phase::Finished;
    }

    pub(super) fn observe(
        &mut self,
        client: &mut LivePty,
        now: Instant,
        view: &ScreenView,
        gate: &SessionApproval,
        input: Input<'_>,
        pending: &mut Option<PtyEvent>,
    ) {
        if !self.answer.enabled() || self.answer.left_to_person().is_some() {
            return;
        }
        let previous = match self.phase {
            Phase::Initial => None,
            Phase::Reading(policy) | Phase::AwaitingNotice(policy) => Some(policy),
            Phase::Finished => return,
        };
        let (selection, local) = match input {
            Input::Foreground(s) => (s, true),
            Input::Original(s) => (s, false),
        };
        if client.declinable.get().is_some()
            || client.enters_written.get() != 0
            || local && (selection.generation != 0 || selection.read != 0)
            || view.folder_question.is_some()
            || view.account_copy.is_some()
            || view.approval.is_some()
            || view.dialog.is_some()
        {
            self.finish();
            return;
        }
        // Antigravity can report work while restoring a login. Its first
        // page and "Finish setup" can then arrive in either order. Wait
        // for both before starting the timer. Later work ends setup.
        let reports = client.reported.as_ref();
        let starting = client.provider == ProviderKind::Antigravity
            && !matches!(self.phase, Phase::Reading(_))
            && reports.is_some_and(ReportedStatuses::antigravity_starting);
        let page = if starting {
            None
        } else {
            if reports.is_some_and(|r| !r.allows_setup(client.provider))
                || matches!(self.phase, Phase::AwaitingNotice(_))
                    && !reports.is_some_and(ReportedStatuses::finishing_setup)
            {
                self.finish();
                return;
            }
            let Some(StartupScreen::Ready(page)) = view.startup else {
                // A blank redraw can interrupt a move. Forget how long the
                // page stood, keeping the last key and its deadline.
                self.answer
                    .observe(now, None, Duration::ZERO, false, &client.modes);
                return;
            };
            Some(page)
        };
        let policy = gate.current();
        if policy.setting() == Some(false)
            || previous.is_some_and(|old| old != policy && policy.changed_by_person(old))
        {
            self.finish();
            return;
        }
        let Some(page) = page else {
            self.phase = Phase::AwaitingNotice(policy);
            return;
        };
        self.phase = Phase::Reading(policy);
        if !policy.enabled || !client.output_current() || !client.folder_stood(now) {
            return;
        }
        self.answer.advance(page);
        let Some(key) = self.answer.observe(
            now,
            Some(&page),
            now.duration_since(client.last_output),
            !selection.current(),
            &client.modes,
        ) else {
            return;
        };
        // Check settings only when a key is due. Slow settings or a newer
        // frame postpone this key without counting it as sent.
        let result =
            match client.allows(pending, |s| s.approve_folder && (local || s.switch_logins)) {
                Allowed::No => LaunchKey::Withheld,
                Allowed::Unknown => LaunchKey::Deferred,
                Allowed::Yes => gate
                    .if_current(policy, || {
                        client.send_launch_key(key, Some(selection), false)
                    })
                    .unwrap_or(LaunchKey::Deferred),
            };
        result.record(&mut self.answer);
    }
}
