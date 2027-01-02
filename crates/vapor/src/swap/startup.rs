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
    policy: Option<SessionPolicy>,
}

impl Setup {
    pub(super) fn new(folder: &FolderAnswerer) -> Self {
        Self {
            answer: LaunchAnswerer::at_launch(folder),
            policy: None,
        }
    }

    pub(super) fn answering(&self, now: Instant) -> bool {
        self.answer.answering(now)
    }

    pub(super) fn finish(&mut self) {
        self.answer.key_withheld();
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
        let (selection, local) = match input {
            Input::Foreground(s) => (s, true),
            Input::Original(s) => (s, false),
        };
        if client.declinable.get().is_some()
            || client.enters_written.get() != 0
            || local && (selection.generation != 0 || selection.read != 0)
            || client
                .reported
                .as_ref()
                .is_some_and(|reports| !reports.allows_setup(client.provider))
            || view.folder_question.is_some()
            || view.account_copy.is_some()
            || view.approval.is_some()
            || view.dialog.is_some()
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
        let policy = gate.current();
        if policy.setting() == Some(false)
            || self
                .policy
                .replace(policy)
                .is_some_and(|old| old != policy && policy.changed_by_person(old))
        {
            self.finish();
            return;
        }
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
