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

/// Called at an escape outside a synchronized update. The previous
/// screen must be checked before an erase, reset or new synchronized
/// update. A partial escape can still be any of these on the next read.
pub(super) fn may_replace_frame(bytes: &[u8]) -> bool {
    let Some(csi) = bytes.strip_prefix(b"\x1b[") else {
        return bytes.len() == 1 || bytes.starts_with(b"\x1bc");
    };
    let Some(end) = csi.iter().take(64).position(|b| (0x40..=0x7e).contains(b)) else {
        return true;
    };
    csi[end] == b'J'
        || (csi[end] == b'h'
            && csi.starts_with(b"?")
            && csi[1..end].split(|&b| b == b';').any(|value| {
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|s| s.parse::<u16>().ok())
                    == Some(2026)
            }))
}

impl LivePty {
    /// The reader can finish another chunk after the final drain but
    /// before the writer lock. Only that refusal proves no bytes went
    /// out. Consume the chunk and recheck the same editor, including
    /// split window titles. Never repeat a write or follow a new frame.
    pub(super) fn write_handoff_part<W: Write>(
        &mut self,
        bytes: &[u8],
        host: &mut W,
        answer_query: bool,
        grace: Duration,
        allowed: impl Fn(&Self) -> bool,
    ) -> Result<bool, String> {
        let state = |pty: &Self| {
            (
                pty.screen.screen_epoch(),
                pty.report_epoch,
                pty.screen.cursor(),
                pty.modes.alt_screen,
                pty.modes.bracketed_paste,
            )
        };
        let before = state(self);
        let deadline = Instant::now() + grace.max(POLL_INTERVAL * 2);
        for _ in 0..8 {
            let mut unread = false;
            let sent = self
                .send_keys_or_defer(bytes, || allowed(self), || unread = true)
                .map_err(|e| format!("failed to write handoff to PTY: {e}"))?;
            if sent {
                if bytes == b"\r" {
                    self.enters_written.set(self.enters_written.get() + 1);
                }
                return Ok(true);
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
