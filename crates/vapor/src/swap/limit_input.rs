// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A numeric menu answer and a one-character request can have identical
//! bytes. Associate Enter with the screen that was visible when it arrived.

use super::*;

#[derive(Default)]
pub(super) struct LimitTurns {
    /// Keys already read when the current frame was about to be shown.
    seen: u64,
    /// Last successfully delivered draft submitted at a client prompt.
    submitted: u64,
}

impl LimitTurns {
    /// Call before forwarding the next output chunk. A late write of a key
    /// queued under a dialog cannot count as a submission at a new prompt.
    pub(super) fn observe(
        &mut self,
        before: MenuSelection<'_>,
        editor: impl FnOnce() -> bool,
    ) -> bool {
        let previous = std::mem::replace(&mut self.seen, before.read);
        let submit = before
            .router
            .input
            .submitted_selection
            .load(Ordering::SeqCst);
        if submit <= previous || submit > before.generation || !editor() {
            return false;
        }
        self.submitted = submit;
        true
    }

    pub(super) fn first(&self, before: MenuSelection<'_>, menu_start: Option<u64>) -> u64 {
        menu_start
            .unwrap_or(before.generation)
            .max(self.submitted.min(before.generation))
    }
}

impl ScreenView {
    pub(super) fn accepts_request(&self, active: &LivePty) -> bool {
        self.dialog.is_none()
            && self.approval.is_none()
            && self.folder_question.is_none()
            && self.account_copy.is_none()
            && !self.model_change
            && is_limit_state(self.classification).is_none()
            && (self.at_empty_prompt
                || shows_draft(to_vt_provider(active.provider), &active.screen))
    }
}
