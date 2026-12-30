// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A numeric menu answer and a one-character request can have identical
//! bytes. Associate Enter with the screen that was visible when it arrived.

use super::*;

#[derive(Default)]
pub(super) struct LimitTurns {
    /// Keys already read when the current frame was about to be shown.
    seen: u64,
    /// Last successfully delivered draft submitted at a client prompt.
    submitted: u64,
    /// The menu on screen, by the input before it, and the keys among that.
    menu: Option<(u64, u64)>,
    /// A shortcut delivered to the visible Codex menu. Retire its draft
    /// only when the client has confirmed an empty editor on a reread.
    shortcut: Option<Box<ApprovalShortcut>>,
    /// The current read can replace a panel and then draw an editor over it.
    panel: Option<Arc<InputProgress>>,
}

struct ApprovalShortcut {
    generation: u64,
    menu: ApprovalRequest,
    rows: Vec<String>,
    repainting: bool,
    /// Screen epoch and first sight of the empty editor under a refusal.
    refusal: Option<(u64, Instant)>,
}

impl LimitTurns {
    /// An earlier client's input cannot be an answer to its replacement.
    pub(super) fn client_switched(&mut self, input: MenuSelection<'_>) {
        self.seen = input.read;
        self.shortcut = None;
    }

    pub(super) fn observe_screen(
        &mut self,
        before: MenuSelection<'_>,
        view: &ScreenView,
        active: &LivePty,
        already_answered: bool,
    ) -> bool {
        // A partial redraw can have no dialog at all. Keep observing while
        // the router has a panel or is waiting for its editor to return.
        self.panel = (active.provider == ProviderKind::Claude
            && before.router.input.watches_panel())
        .then(|| Arc::clone(&before.router.input));
        if before.read != self.seen {
            self.shortcut = None;
            if !already_answered
                && before.generation == self.seen.wrapping_add(1)
                && let Some(menu) = &view.approval
                && !view.remembered
                && active.provider == ProviderKind::Codex
                && let Some(key) = before
                    .router
                    .keys
                    .lock()
                    .ok()
                    .and_then(|keys| keys.lone_letter)
                && before.current()
            {
                let rows = active.screen.visible_lines();
                let asking = vapor_vt::codex_request_rows(&rows, active.screen.cols());
                if codex_choice_key(&asking, menu, key) {
                    self.shortcut = Some(Box::new(ApprovalShortcut {
                        generation: before.generation,
                        menu: menu.clone(),
                        rows,
                        repainting: false,
                        refusal: None,
                    }));
                }
            }
        }
        self.observe(before, || view.accepts_request(active))
    }

    /// A completed draft or picker can be erased in the same read, or a
    /// second read can already be queued. Either can veto a shortcut. Only
    /// finish_approval can confirm one after output catches up.
    pub(super) fn absorb_output(
        &mut self,
        active: &mut LivePty,
        chunk: &[u8],
        answer_query: bool,
        approver: &mut Approver,
    ) -> bool {
        if self.shortcut.is_none() && approver.offered_menu().is_none() {
            if let Some(input) = self.panel.take() {
                return input.absorb_panel(active, chunk, answer_query);
            }
            return active.absorb(chunk, answer_query);
        }
        let mut frames = 128;
        let mut last = None;
        let mut observe = |pty: &LivePty| {
            if self.shortcut.is_none() && approver.offered_menu().is_none() {
                return;
            }
            let screen = &pty.screen;
            if !screen.frame_complete()
                || !screen.drawn_since_resize()
                || last == Some(screen.screen_epoch())
            {
                return;
            }
            last = Some(screen.screen_epoch());
            if frames == 0 {
                self.shortcut = None;
                approver.withdraw_offer();
                return;
            }
            frames -= 1;
            // A complete frame can displace a menu even when another copy of
            // the same request is all that remains at the end of the read.
            if let Some(offered) = approver.offered_menu() {
                let menu = vapor_vt::read_approval_request(to_vt_provider(pty.provider), screen);
                let menu = menu.map(|menu| pty.looks.whole(&menu).unwrap_or(menu));
                let same = match &menu {
                    Some(menu) => {
                        offered.same_menu(menu) || (pty.looks.on() && offered.could_be(menu))
                    }
                    // The client draws the menu again for another size.
                    None => pty.looks.on(),
                };
                if !same {
                    approver.withdraw_offer();
                }
            }
            if self
                .shortcut
                .as_mut()
                .is_some_and(|shortcut| shortcut.displaced(screen))
            {
                self.shortcut = None;
            }
        };
        // A cursor move can replace a command and restore it without clearing the screen.
        let reported = active.absorb_before(chunk, answer_query, Boundary::Edit, &mut observe);
        observe(active);
        reported
    }

    pub(super) fn finish_approval(
        &mut self,
        frame: ApprovalFrame<'_>,
        view: &ScreenView,
        router: &InputRouter,
        active: &LivePty,
        now: Instant,
    ) {
        use vapor_vt::CodexEditor;
        let Some(shortcut) = &mut self.shortcut else {
            return;
        };
        if shortcut.repainting || matches!(frame, ApprovalFrame::Incomplete) {
            return;
        }
        let refusal = view.dialog.is_none()
            && view.classification == ScreenClassification::Codex(CodexState::UsageLimitRefusal);
        let editor = vapor_vt::codex_editor(&active.screen.visible_lines());
        let empty = match (frame, editor) {
            // A refusal can replace work within the same PTY read. It
            // displaces the review even when it confirms the person's key.
            (ApprovalFrame::OtherDialog, Some(CodexEditor::Drawing)) if refusal => return,
            (ApprovalFrame::OtherDialog, Some(CodexEditor::EmptyAtLimit)) if refusal => {
                let epoch = active.screen.screen_epoch();
                let Some((_, since)) = shortcut.refusal.filter(|(first, _)| *first == epoch) else {
                    shortcut.refusal = Some((epoch, now));
                    return;
                };
                if now.saturating_duration_since(since) < APPROVAL_REDRAW_SETTLE {
                    return;
                }
                true
            }
            (ApprovalFrame::OtherDialog, _) | (_, Some(CodexEditor::Draft)) => false,
            (ApprovalFrame::Progress, _) => view.at_empty_working_composer || view.at_empty_prompt,
            _ => return,
        };
        let pressed = shortcut.generation;
        self.shortcut = None;
        if empty {
            router.forget_draft_at(pressed);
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
        let submit = before.router.input.submitted();
        if submit <= previous || submit > before.generation || !editor() {
            return false;
        }
        self.submitted = submit;
        true
    }

    /// The keys from before the limit, or from before the menu that it replaced. A menu
    /// counts the pointer too, so its start says only that it is the same menu.
    pub(super) fn first(&mut self, before: MenuSelection<'_>, menu_start: Option<u64>) -> u64 {
        self.menu = menu_start.map(|start| match self.menu {
            Some(menu) if menu.0 == start => menu,
            _ => (start, before.generation),
        });
        let keys = self.menu.map_or(before.generation, |(_, keys)| keys);
        keys.max(self.submitted.min(before.generation))
    }
}

impl ApprovalShortcut {
    fn displaced(&mut self, screen: &VtScreen) -> bool {
        use vapor_vt::{CodexEditor, ProviderKind::Codex};
        let lines = screen.visible_lines();
        if lines == self.rows {
            self.repainting = false;
            return false;
        }
        match vapor_vt::codex_editor(&lines) {
            Some(CodexEditor::Draft) => {}
            Some(_) => return false,
            None => {
                if matches!(
                    vapor_vt::classify_codex_lines(&lines),
                    CodexState::UsageLimitRefusal | CodexState::RateLimitWarning
                ) || vapor_vt::shows_draft_lines(Codex, &lines)
                {
                    return true;
                }
                if vapor_vt::client_dialog_lines(Codex, &lines).is_none() {
                    return false;
                }
                if read_approval_request_lines(Codex, &lines, screen.cols()).as_ref()
                    == Some(&self.menu)
                {
                    self.repainting = false;
                    return false;
                }
            }
        }
        // A numbered choice can look like an editor or a different
        // dialog halfway through a row. Hold the key until the same
        // request returns. Any different draft or choice vetoes it.
        if let Some(last) = lines.iter().rposition(|row| !row.is_empty())
            && self
                .rows
                .get(last)
                .is_some_and(|row| row.starts_with(&lines[last]))
            && self.rows[..last] == lines[..last]
        {
            self.repainting = true;
            return false;
        }
        true
    }
}

/// A letter in the command, reason or scrollback cannot be a shortcut.
/// Inspect only the numbered choices of a recognized Codex request.
pub(super) fn codex_choice_key(lines: &[String], menu: &ApprovalRequest, key: u8) -> bool {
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
            let row = row.trim_start_matches(['›', '»']).trim_start();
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

#[derive(Clone, Copy)]
pub(super) enum Boundary {
    Frame,
    Edit,
}

impl Boundary {
    /// A partial escape can still clear the screen on the next read.
    /// A shortcut also needs a check before an in-place edit. Advancing
    /// to a blank line while drawing a menu does not replace the menu.
    pub(super) fn reached(self, screen: &VtScreen, bytes: &[u8]) -> bool {
        let editing = matches!(self, Self::Edit);
        match bytes {
            [0x1b, ..] => {}
            [b'\r', b'\n', ..] => return false,
            [8 | 9 | 13, ..] => return editing,
            [10..=12, ..] => {
                return editing
                    && screen
                        .grid()
                        .get(screen.cursor().0 + 1)
                        .is_none_or(|row| row.iter().any(|c| !c.is_whitespace()));
            }
            _ => return false,
        }
        let Some(csi) = bytes.strip_prefix(b"\x1b[") else {
            return bytes.len() == 1 || bytes.starts_with(b"\x1bc");
        };
        let Some(end) = csi.iter().take(64).position(|b| (0x40..=0x7e).contains(b)) else {
            return true;
        };
        csi[end] == b'J'
            || (editing && matches!(csi[end], b'A'..=b'H' | b'K' | b'd' | b'f'))
            || (csi[end] == b'h'
                && csi.starts_with(b"?")
                && csi[1..end].split(|&b| b == b';').any(|value| {
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse::<u16>().ok())
                        == Some(2026)
                }))
    }
}

#[derive(PartialEq, Eq)]
enum HandoffPaint {
    Exact(u64),
    CodexLogo(Vec<String>),
}

impl LivePty {
    /// The logo can move while the editor and terminal modes stay fixed.
    /// Keep comparisons local to delivery. Health and steering count every read.
    pub(super) fn handoff_frame(&self) -> impl PartialEq + use<> {
        let paint = match self.provider {
            ProviderKind::Codex => vapor_vt::codex_logo_frame(&self.screen),
            _ => None,
        };
        (
            paint.map_or(
                HandoffPaint::Exact(self.screen.screen_epoch()),
                HandoffPaint::CodexLogo,
            ),
            self.report_epoch,
            self.progress_seq,
            self.screen.cursor(),
            self.screen.cols(),
            self.modes.alt_screen,
            self.modes.bracketed_paste,
        )
    }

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
        let before = self.handoff_frame();
        let deadline = Instant::now() + grace.max(POLL_INTERVAL * 2);
        loop {
            let mut unread = false;
            let sent = self
                .send_keys_or_defer(bytes, || allowed(self), || unread = true)
                .map_err(|e| format!("failed to write handoff to PTY: {e}"))?;
            if sent {
                if bytes == b"\r" {
                    self.record_enter();
                } else {
                    // Delivery can consume a welcome redraw before returning.
                    self.paste_screen = Some(self.last_change);
                }
                return Ok(true);
            }
            if !unread || Instant::now() >= deadline {
                return Ok(false);
            }
            let caught_up = self.pump_while(
                host,
                answer_query,
                deadline.saturating_duration_since(Instant::now()),
                |pty| pty.output_current() && pty.screen.frame_complete(),
                |pty| !pty.screen.frame_complete() || pty.handoff_frame() == before,
            )?;
            if caught_up != prompt::PromptWait::Ready
                || Instant::now() >= deadline
                || self.handoff_frame() != before
            {
                return Ok(false);
            }
        }
    }
}
