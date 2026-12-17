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

impl LivePty {
    /// The reader can finish another chunk after the final drain but
    /// before the writer lock. Only that refusal proves no bytes went
    /// out. Consume the chunk and recheck the composer state, including
    /// split window titles or upper-screen logo animations. Never repeat a
    /// write or follow a new composer/dialog frame.
    pub(super) fn write_handoff_part<W: Write>(
        &mut self,
        bytes: &[u8],
        host: &mut W,
        answer_query: bool,
        grace: Duration,
        allowed: impl Fn(&Self) -> bool,
        input_idle: impl Fn() -> bool,
    ) -> Result<bool, String> {
        let state = |pty: &Self| {
            (
                pty.composer_digest,
                pty.composer_change_count,
                pty.report_epoch,
                pty.modes.alt_screen,
                pty.modes.bracketed_paste,
            )
        };
        let before = state(self);
        let deadline = Instant::now() + grace.max(POLL_INTERVAL * 2);
        for _ in 0..8 {
            if !input_idle() {
                if !allowed(self) || Instant::now() >= deadline {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let mut unread = false;
            let sent = self
                .send_keys_or_defer(bytes, || allowed(self) && input_idle(), || unread = true)
                .map_err(|e| format!("failed to write handoff to PTY: {e}"))?;
            if sent {
                if bytes == b"\r" {
                    self.enters_written.set(self.enters_written.get() + 1);
                }
                return Ok(true);
            }
            if !input_idle() {
                if !allowed(self) || Instant::now() >= deadline {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            if !unread || Instant::now() >= deadline {
                return Ok(false);
            }
            self.pump(
                host,
                answer_query,
                deadline.saturating_duration_since(Instant::now()),
                |pty| state(pty) != before || (pty.output_current() && pty.screen.frame_complete()),
            )?;
            if state(self) != before || !self.output_current() || !self.screen.frame_complete() {
                return Ok(false);
            }
        }
        Ok(false)
    }
}
