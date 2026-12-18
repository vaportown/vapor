// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A numeric menu answer and a one-character request can have identical
//! bytes. Associate Enter with the screen that was visible when it arrived.

use super::*;

/// A narrow subset of terminal reports cannot edit a prompt. Never
/// discount a split report, a mouse event, an arbitrary OSC string,
/// or even one extra byte in a read containing a valid reply.
pub(super) fn handoff_replies_only(mut bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    while !bytes.is_empty() {
        match bytes {
            [0x1b, b'[', b'I' | b'O', rest @ ..] => bytes = rest,
            [
                0x1b,
                b']',
                b'1',
                b'0'..=b'2',
                b';',
                b'r',
                b'g',
                b'b',
                b':',
                rgb @ ..,
            ] => {
                let mut rest = rgb;
                for component in 0..3 {
                    if component != 0 {
                        let Some(next) = rest.strip_prefix(b"/") else {
                            return false;
                        };
                        rest = next;
                    }
                    let digits = rest.iter().take_while(|b| b.is_ascii_hexdigit()).count();
                    if !(1..=4).contains(&digits) {
                        return false;
                    }
                    rest = &rest[digits..];
                }
                bytes = match rest {
                    [7, next @ ..] | [0x1b, b'\\', next @ ..] => next,
                    _ => return false,
                };
            }
            _ => return false,
        }
    }
    true
}

#[derive(Default)]
pub(super) struct LimitTurns {
    /// Keys already read when the current frame was about to be shown.
    seen: u64,
    /// Last successfully delivered draft submitted at a client prompt.
    submitted: u64,
    /// A shortcut delivered to the visible Codex menu. Retire its draft
    /// only when the client has confirmed an empty editor on a reread.
    shortcut: Option<u64>,
}

impl LimitTurns {
    /// An earlier client's input cannot be an answer to its replacement.
    pub(super) fn client_switched(&mut self, input: MenuSelection<'_>) {
        self.seen = input.read;
        self.shortcut = None;
    }

    // spec[impl approval-request.reread]
    pub(super) fn observe_screen(
        &mut self,
        before: MenuSelection<'_>,
        view: &ScreenView,
        active: &LivePty,
        already_answered: bool,
    ) -> bool {
        if before.read != self.seen {
            self.shortcut = None;
            if !already_answered
                && before.generation == self.seen.wrapping_add(1)
                && let Some(menu) = &view.approval
                && active.provider == ProviderKind::Codex
                && let Some(key) = before
                    .router
                    .keys
                    .lock()
                    .ok()
                    .and_then(|keys| keys.lone_letter)
                && before.current()
                && codex_choice_key(&active.screen, menu, key)
            {
                self.shortcut = Some(before.generation);
            }
        }
        self.observe(before, || view.accepts_request(active))
    }

    pub(super) fn finish_approval(
        &mut self,
        frame: ApprovalFrame<'_>,
        view: &ScreenView,
        router: &InputRouter,
    ) {
        match frame {
            ApprovalFrame::OtherDialog => self.shortcut = None,
            ApprovalFrame::Progress => {
                if let Some(pressed) = self.shortcut.take()
                    && (view.at_empty_working_composer || view.at_empty_prompt)
                {
                    let flushed = router.input_generation();
                    if router.selection().generation == pressed {
                        router.forget_draft_at(flushed);
                    }
                }
            }
            _ => {}
        }
    }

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

/// A letter in the command, reason or scrollback cannot be a shortcut.
/// Inspect only the numbered choices of a recognized Codex request.
fn codex_choice_key(screen: &VtScreen, menu: &ApprovalRequest, key: u8) -> bool {
    let lines = screen.visible_lines();
    let mut rows = lines
        .iter()
        .rev()
        .map(|line| line.trim())
        .filter(|row| !row.is_empty());
    for n in (1..=menu.choice_count).rev() {
        // The last choice can have a footer below it. Above that choice,
        // the first row we see is the end of the preceding label, even
        // when its shortcut wrapped several rows below its number.
        let mut last = None;
        let Some((number, label)) = rows.find_map(|row| {
            if n < menu.choice_count {
                last.get_or_insert(row);
            }
            let row = row.trim_start_matches('›').trim_start();
            let (number, label) = row.split_once(". ")?;
            Some((number.parse::<usize>().ok()?, label))
        }) else {
            return false;
        };
        if n != number {
            return false;
        }
        if (label.starts_with("Yes, ") || label.starts_with("No, "))
            && last
                .unwrap_or(label)
                .split_whitespace()
                .next_back()
                .is_some_and(|hint| hint.as_bytes() == [b'(', key, b')'])
        {
            return true;
        }
    }
    false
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
